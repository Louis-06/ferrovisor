import Testing

@testable import FerrovisorKit

@Suite struct MissingToolsHintTests {
    private func tool(_ name: String) -> ToolCheck { ToolCheck(name: name, path: nil, ok: false) }

    @Test func installableParHomebrew() {
        #expect(
            MissingToolsHint.command(for: [tool("swtpm"), tool("smbd")]) == "brew install swtpm samba")
        #expect(MissingToolsHint.command(for: [tool("smbd")]) == "brew install samba")
    }

    @Test func outilsConstruitsParFerrovisor() {
        #expect(
            MissingToolsHint.command(for: [tool("fv-vmm"), tool("firmware Ferrovisor")])
                == "scripts/build-vmm.sh ; scripts/build-firmware.sh")
        #expect(
            MissingToolsHint.command(for: [tool("swtpm"), tool("pile 3D")])
                == "brew install swtpm ; scripts/build-3d-stack.sh")
    }

    @Test func aucunOutilDeLAncienMoteurNEstReclame() {
        // Un diagnostic tel que le cœur le produit : rien ne mentionne l'ancien moteur.
        let tout = ["fv-vmm", "firmware Ferrovisor", "swtpm", "smbd", "pile 3D"].map(tool)
        #expect(!MissingToolsHint.command(for: tout).lowercased().contains("qemu"))
        #expect(MissingToolsHint.command(for: []) == "")
    }
}
