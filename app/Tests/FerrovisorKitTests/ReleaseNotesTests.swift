import Testing

@testable import FerrovisorKit

@Suite struct ReleaseNotesTests {
    @Test func miseAuPropre() {
        let notes = "# Titre\n\nUn paragraphe\nreplié.\n\n> [!WARNING]\n> **Alpha.** Texte\n> cité.\n\n- un\n  suite\n- deux\n\n| a | b |\n|---|---|"
        #expect(
            ReleaseNotes.text(notes)
                == "**Titre**\n\nUn paragraphe replié.\n\n**Alpha.** Texte cité.\n\n• un suite\n• deux\n\n| a | b |\n|---|---|")
        #expect(ReleaseNotes.text("").isEmpty)
    }
}
