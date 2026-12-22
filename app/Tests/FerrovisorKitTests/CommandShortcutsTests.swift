import Testing

@testable import FerrovisorKit

@Suite struct CommandShortcutsTests {
    let cmd: ModifierSet = [.command]

    @Test func lettresTraduites() {
        for c in "cvxazsfwtnpybiuroldegjk" {
            #expect(
                CommandShortcuts.controlLetter(characters: String(c), keyCode: 0xFF, flags: cmd) == c)
        }
        // Majuscule (⌘⇧Z) : la lettre reste z, Maj est conservée par l'appelant.
        #expect(
            CommandShortcuts.controlLetter(characters: "Z", keyCode: 6, flags: [.command, .shift])
                == "z")
    }

    @Test func quitterMasquerReduireRestentAuMac() {
        for c in "qhm" {
            #expect(CommandShortcuts.controlLetter(characters: String(c), keyCode: 0, flags: cmd) == nil)
        }
    }

    @Test func autresCombinaisonsGardentLeurRole() {
        // ⌘ seul, sans ⌘, avec Ctrl ou Option, chiffres, Espace, Tab : inchangés.
        #expect(CommandShortcuts.controlLetter(characters: "c", keyCode: 8, flags: []) == nil)
        #expect(CommandShortcuts.controlLetter(characters: "c", keyCode: 8, flags: [.shift]) == nil)
        #expect(CommandShortcuts.controlLetter(characters: "c", keyCode: 8, flags: [.command, .control]) == nil)
        #expect(CommandShortcuts.controlLetter(characters: "s", keyCode: 1, flags: [.command, .option]) == nil)
        #expect(CommandShortcuts.controlLetter(characters: "1", keyCode: 0x12, flags: cmd) == nil)
        #expect(CommandShortcuts.controlLetter(characters: " ", keyCode: 0x31, flags: cmd) == nil)
        #expect(CommandShortcuts.controlLetter(characters: "\t", keyCode: 0x30, flags: cmd) == nil)
        #expect(CommandShortcuts.controlLetter(characters: nil, keyCode: 0x7B, flags: cmd) == nil)
    }

    /// Clavier AZERTY : la touche « A » a le code 0x0C (position du Q) et « Q » le code 0x00 :
    /// c'est la lettre produite qui compte, pas la position (⌘A ne doit pas devenir ⌘Q et inversement).
    @Test func clavierAzertyLaLettreFaitFoi() {
        #expect(CommandShortcuts.controlLetter(characters: "a", keyCode: 0x0C, flags: cmd) == "a")
        #expect(CommandShortcuts.controlLetter(characters: "q", keyCode: 0x00, flags: cmd) == nil)
        #expect(CommandShortcuts.controlLetter(characters: "z", keyCode: 0x0D, flags: cmd) == "z")
        #expect(CommandShortcuts.controlLetter(characters: "w", keyCode: 0x06, flags: cmd) == "w")
    }

    @Test func dispositionNonLatineRepliSurLaPosition() {
        // Cyrillique : ⌘С (С cyrillique) sur la position de C (0x08) devient Ctrl+C.
        #expect(CommandShortcuts.controlLetter(characters: "с", keyCode: 0x08, flags: cmd) == "c")
        // Position de Q : reste au Mac.
        #expect(CommandShortcuts.controlLetter(characters: "й", keyCode: 0x0C, flags: cmd) == nil)
    }

    @Test func sequenceCtrlLettre() {
        let s = CommandShortcuts.controlSequence(
            letter: "c", keyCode: 8, shift: false, guestPressed: [])
        #expect(s == [.key(0x3B, down: true), .char("c"), .key(0x3B, down: false)])
    }

    @Test func sequenceAvecMajEtRelacheLaToucheWindows() {
        // La touche Windows est déjà enfoncée côté invité (⌘ tenue après un Win+E) : relâchée d'abord.
        let s = CommandShortcuts.controlSequence(
            letter: "z", keyCode: 6, shift: true, guestPressed: [0x37])
        #expect(
            s == [
                .key(0x37, down: false), .key(0x3B, down: true), .key(0x38, down: true), .char("z"),
                .key(0x38, down: false), .key(0x3B, down: false),
            ])
    }

    @Test func sequencePositionsPhysiques() {
        let s = CommandShortcuts.controlSequence(
            letter: nil, keyCode: 0x0C, shift: false, guestPressed: [])
        #expect(
            s == [
                .key(0x3B, down: true), .key(0x0C, down: true), .key(0x0C, down: false),
                .key(0x3B, down: false),
            ])
    }

    @Test func commandeSeuleResteLaToucheWindows() {
        var r = CommandShortcuts.commandChange(code: 0x37, down: true, pending: nil, guestPressed: [])
        #expect(r.actions.isEmpty)  // rien n'est envoyé à l'appui
        #expect(r.pending == 0x37)
        r = CommandShortcuts.commandChange(code: 0x37, down: false, pending: r.pending, guestPressed: [])
        #expect(r.actions == [.key(0x37, down: true), .key(0x37, down: false)])  // menu Démarrer
        #expect(r.pending == nil)
    }

    @Test func commandeUtiliseeNeOuvrePasLeMenuDemarrer() {
        // ⌘C a consommé l'attente : le relâchement de ⌘ ne renvoie rien.
        let r = CommandShortcuts.commandChange(code: 0x37, down: false, pending: nil, guestPressed: [])
        #expect(r.actions.isEmpty)
        // Win déjà transmise (⌘E) : le relâchement la relâche.
        let w = CommandShortcuts.commandChange(
            code: 0x37, down: false, pending: nil, guestPressed: [0x37])
        #expect(w.actions == [.key(0x37, down: false)])
    }

    @Test func reservesDeCoherenceParCaractere() {
        // ⌘Q reste au Mac quelle que soit la position (AZERTY : code 0x00), ⌘A (code 0x0C) part vers Windows.
        #expect(shortcutReservedByMac(keyCode: 0x00, characters: "q", command: true, control: false))
        #expect(!shortcutReservedByMac(keyCode: 0x0C, characters: "a", command: true, control: false))
        #expect(shortcutReservedByMac(keyCode: 0x04, characters: "h", command: true, control: false))
        #expect(shortcutReservedByMac(keyCode: 0x31, characters: " ", command: true, control: false))
        #expect(shortcutReservedByMac(keyCode: 0x30, characters: "\t", command: true, control: false))
        #expect(shortcutReservedByMac(keyCode: 0x08, characters: "c", command: true, control: true))
        #expect(!shortcutReservedByMac(keyCode: 0x08, characters: "c", command: true, control: false))
        #expect(!shortcutReservedByMac(keyCode: 0x08, characters: "c", command: false, control: false))
    }
}
