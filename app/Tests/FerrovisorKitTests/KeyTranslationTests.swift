import Testing

@testable import FerrovisorKit

@Suite struct KeyTranslationTests {
    @Test func caracteresImprimables() {
        #expect(KeyTranslation.decide(keyCode: 0x00, characters: "q", flags: []) == .characters("q"))
        #expect(
            KeyTranslation.decide(keyCode: 0x00, characters: "Q", flags: [.shift]) == .characters("Q"))
        #expect(
            KeyTranslation.decide(keyCode: 0x13, characters: "é", flags: [.option])
                == .characters("é"))
        #expect(
            KeyTranslation.decide(keyCode: 0x1D, characters: "@", flags: [.option])
                == .characters("@"))
        #expect(KeyTranslation.decide(keyCode: 0x31, characters: " ", flags: []) == .characters(" "))
    }

    @Test func plusieursCaracteres() {
        // Touche morte suivie d'une touche qui ne se compose pas : « ^x ».
        #expect(KeyTranslation.decide(keyCode: 0x07, characters: "^x", flags: []) == .characters("^x"))
    }

    @Test func toucheMorteEnAttente() {
        #expect(KeyTranslation.decide(keyCode: 0x21, characters: "", flags: []) == .waitDead)
        #expect(KeyTranslation.decide(keyCode: 0x21, characters: nil, flags: []) == .waitDead)
    }

    @Test func nonImprimablesPositionnelles() {
        for code: UInt16 in [0x24, 0x30, 0x33, 0x35, 0x75, 0x7B, 0x7E, 0x7A, 0x6F, 0x73, 0x79, 0x4C] {
            #expect(KeyTranslation.decide(keyCode: code, characters: "\u{F700}", flags: []) == .positional)
            // Même avec des caractères « normaux » : la touche l'emporte.
            #expect(KeyTranslation.decide(keyCode: code, characters: "x", flags: []) == .positional)
        }
    }

    @Test func raccourcisPositionnels() {
        #expect(KeyTranslation.decide(keyCode: 0x08, characters: "c", flags: [.command]) == .positional)
        #expect(KeyTranslation.decide(keyCode: 0x08, characters: "\u{03}", flags: [.control]) == .positional)
        #expect(
            KeyTranslation.decide(keyCode: 0x08, characters: "ç", flags: [.control, .option])
                == .positional)
    }

    @Test func controlesEtZonePriveePositionnels() {
        #expect(KeyTranslation.decide(keyCode: 0x00, characters: "\u{7F}", flags: []) == .positional)
        #expect(KeyTranslation.decide(keyCode: 0x00, characters: "\r", flags: []) == .positional)
        #expect(KeyTranslation.decide(keyCode: 0x00, characters: "\u{F728}", flags: []) == .positional)
    }

    @Test func pavéNumériqueTraduit() {
        #expect(KeyTranslation.decide(keyCode: 0x52, characters: "0", flags: []) == .characters("0"))
        #expect(KeyTranslation.decide(keyCode: 0x45, characters: "+", flags: []) == .characters("+"))
    }
}
