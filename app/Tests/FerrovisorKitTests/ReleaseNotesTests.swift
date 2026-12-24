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

    @Test func seulsLesLiensGitHubRestent() {
        let links = { (s: String) in ReleaseNotes.attributed(s).runs.compactMap(\.link?.absoluteString) }
        #expect(links("[a](https://github.com/x/y)") == ["https://github.com/x/y"])
        for bad in ["http://github.com/x", "file:///etc", "ssh://github.com", "https://github.com.exemple.fr",
                    "https://a@github.com/", "vnc://x"] {
            #expect(links("[a](\(bad)) <\(bad)>").isEmpty)
        }
        #expect(String(ReleaseNotes.attributed("**a** [b](file:///c)").characters) == "a b")
    }
}
