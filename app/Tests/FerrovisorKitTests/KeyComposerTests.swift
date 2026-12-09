import Carbon.HIToolbox
import Testing

@testable import FerrovisorKit

/// Disposition factice : table `(touche, modificateurs, état) → (caractères, nouvel état)`.
private final class FakeLayout: KeyLayoutTranslating {
    var table: [String: (String, UInt32)] = [:]
    var reloads = 0
    var calls: [(UInt16, UInt32, UInt32)] = []

    func translate(keyCode: UInt16, modifierKeyState: UInt32, deadKeyState: UInt32)
        -> (characters: String, deadKeyState: UInt32)?
    {
        calls.append((keyCode, modifierKeyState, deadKeyState))
        let key = "\(keyCode)/\(modifierKeyState)/\(deadKeyState)"
        guard let r = table[key] else { return ("", 0) }
        return (r.0, r.1)
    }
    func reload() { reloads += 1 }
}

private func fakeFrench() -> FakeLayout {
    let l = FakeLayout()
    l.table = [
        "33/0/0": ("", 1),  // ^ morte
        "14/0/1": ("ê", 0),  // e après ^
        "7/0/1": ("^x", 0),  // pas de composition
        "49/0/1": ("^", 0),  // Espace après ^
        "33/2/0": ("", 2),  // ¨ morte (Maj)
        "14/0/0": ("e", 0),
        "14/4/0": ("E", 0),
        "19/4/0": ("É", 0),  // Verr. maj + 2
        "45/8/0": ("", 3),  // Option+N : ~ morte
        "49/0/3": ("~", 0),
    ]
    return l
}

@Suite struct KeyComposerTests {
    private func make() -> (KeyTranslator, FakeLayout) {
        let l = fakeFrench()
        return (KeyTranslator(layout: l), l)
    }

    @Test func toucheMortePuisVoyelleCompose() {
        let (t, _) = make()
        #expect(t.decide(keyCode: 33, flags: [], capsLock: false, fallbackCharacters: "") == .waitDead)
        #expect(t.hasPendingDeadKey)
        // `characters` AppKit dirait « e » : on ignore ce repli quand la disposition répond.
        #expect(t.decide(keyCode: 14, flags: [], capsLock: false, fallbackCharacters: "e") == .characters("ê"))
        #expect(!t.hasPendingDeadKey)
        #expect(t.decide(keyCode: 14, flags: [], capsLock: false, fallbackCharacters: "e") == .characters("e"))
    }

    @Test func sansCompositionDeuxCaracteres() {
        let (t, _) = make()
        _ = t.decide(keyCode: 33, flags: [], capsLock: false, fallbackCharacters: nil)
        #expect(t.decide(keyCode: 7, flags: [], capsLock: false, fallbackCharacters: nil) == .characters("^x"))
    }

    @Test func toucheMorteSeuleViaEspace() {
        let (t, _) = make()
        _ = t.decide(keyCode: 33, flags: [], capsLock: false, fallbackCharacters: nil)
        #expect(t.decide(keyCode: 49, flags: [], capsLock: false, fallbackCharacters: nil) == .characters("^"))
        _ = t.decide(keyCode: 45, flags: [.option], capsLock: false, fallbackCharacters: nil)
        #expect(t.decide(keyCode: 49, flags: [], capsLock: false, fallbackCharacters: nil) == .characters("~") )
    }

    @Test func modificateursTransmis() {
        let (t, l) = make()
        _ = t.decide(keyCode: 33, flags: [.shift], capsLock: false, fallbackCharacters: nil)
        #expect(l.calls.last?.1 == 2)
        t.reset()
        #expect(t.decide(keyCode: 19, flags: [], capsLock: true, fallbackCharacters: nil) == .characters("É"))
        #expect(KeyTranslator.modifierKeyState(flags: [.shift, .option], capsLock: true) == 2 | 4 | 8)
        #expect(KeyTranslator.modifierKeyState(flags: [.command, .control], capsLock: false) == 0)
    }

    @Test func frappePositionnelleRemetAZero() {
        let (t, l) = make()
        _ = t.decide(keyCode: 33, flags: [], capsLock: false, fallbackCharacters: nil)
        #expect(t.hasPendingDeadKey)
        #expect(t.decide(keyCode: 0x7B, flags: [], capsLock: false, fallbackCharacters: nil) == .positional)
        #expect(!t.hasPendingDeadKey)
        _ = t.decide(keyCode: 33, flags: [], capsLock: false, fallbackCharacters: nil)
        #expect(t.decide(keyCode: 8, flags: [.command], capsLock: false, fallbackCharacters: "c") == .positional)
        #expect(!t.hasPendingDeadKey)
        // La disposition n'a pas été interrogée pour les frappes positionnelles.
        #expect(!l.calls.contains { $0.0 == 0x7B || $0.0 == 8 })
    }

    @Test func resetExplicite() {
        let (t, _) = make()
        _ = t.decide(keyCode: 33, flags: [], capsLock: false, fallbackCharacters: nil)
        t.reset()
        #expect(t.decide(keyCode: 14, flags: [], capsLock: false, fallbackCharacters: nil) == .characters("e"))
    }

    @Test func repetitionDeToucheMorteIgnoree() {
        let (t, l) = make()
        _ = t.decide(keyCode: 33, flags: [], capsLock: false, fallbackCharacters: nil)
        let n = l.calls.count
        #expect(t.decide(keyCode: 33, flags: [], capsLock: false, isRepeat: true, fallbackCharacters: nil) == .waitDead)
        #expect(l.calls.count == n)
        #expect(t.hasPendingDeadKey)
    }

    @Test func sortieVideSansToucheMorte() {
        let (t, _) = make()
        #expect(t.decide(keyCode: 50, flags: [.option], capsLock: false, fallbackCharacters: nil) == .noOutput)
    }

    @Test func rechargeDeLaDisposition() {
        let (t, l) = make()
        _ = t.decide(keyCode: 33, flags: [], capsLock: false, fallbackCharacters: nil)
        t.reloadLayout()
        #expect(l.reloads == 1)
        #expect(!t.hasPendingDeadKey)
    }

    @Test func sansDispositionRepliSurCharacters() {
        let t = KeyTranslator(layout: nil)
        #expect(t.decide(keyCode: 14, flags: [], capsLock: false, fallbackCharacters: "e") == .characters("e"))
        #expect(t.decide(keyCode: 33, flags: [], capsLock: false, fallbackCharacters: "") == .waitDead)
    }
}

/// Tests sur la vraie disposition « Français » de macOS (ignorés si elle n'est pas installée).
@MainActor
@Suite struct FrenchSystemLayoutTests {
    private static let french = SystemKeyLayout(inputSourceID: "com.apple.keylayout.French", keyboardType: 40)

    private func translator() -> KeyTranslator { KeyTranslator(layout: Self.french) }
    private func press(_ t: KeyTranslator, _ code: UInt16, _ flags: ModifierSet = [], caps: Bool = false) -> KeyAction {
        t.decide(keyCode: code, flags: flags, capsLock: caps, fallbackCharacters: nil)
    }

    @Test(.enabled(if: SystemKeyLayout(inputSourceID: "com.apple.keylayout.French").isAvailable))
    func accentCirconflexe() {
        let t = translator()
        #expect(press(t, 0x21) == .waitDead)
        #expect(press(t, 0x0E) == .characters("ê"))
        #expect(press(t, 0x21) == .waitDead)
        #expect(press(t, 0x0C) == .characters("â"))
    }

    @Test(.enabled(if: SystemKeyLayout(inputSourceID: "com.apple.keylayout.French").isAvailable))
    func trema() {
        let t = translator()
        #expect(press(t, 0x21, [.shift]) == .waitDead)
        #expect(press(t, 0x0E) == .characters("ë"))
    }

    @Test(.enabled(if: SystemKeyLayout(inputSourceID: "com.apple.keylayout.French").isAvailable))
    func tilde() {
        let t = translator()
        #expect(press(t, 0x2D, [.option]) == .waitDead)
        #expect(press(t, 0x2D) == .characters("ñ"))
        // Morte seule (Espace) : un caractère « tilde », pas de caractère nu perdu.
        #expect(press(t, 0x2D, [.option]) == .waitDead)
        guard case .characters(let s) = press(t, 0x31) else {
            Issue.record("Espace après ˜ devrait produire un caractère")
            return
        }
        #expect(s.first == "~" || s.first == "\u{02DC}")
    }

    @Test(.enabled(if: SystemKeyLayout(inputSourceID: "com.apple.keylayout.French").isAvailable))
    func morteSansComposition() {
        let t = translator()
        #expect(press(t, 0x21) == .waitDead)
        // ^ puis « t » : pas de composition, les deux caractères sont produits.
        #expect(press(t, 0x11) == .characters("^t"))
    }

    @Test(.enabled(if: SystemKeyLayout(inputSourceID: "com.apple.keylayout.French").isAvailable))
    func caracteresDirects() {
        let t = translator()
        #expect(press(t, 0x13, [], caps: true) == .characters("É"))
        #expect(press(t, 0x13) == .characters("é"))
        #expect(press(t, 0x12) == .characters("&"))
        #expect(press(t, 0x00, [.shift]) == .characters("Q"))
        #expect(press(t, 0x08, [.command]) == .positional)
    }
}
