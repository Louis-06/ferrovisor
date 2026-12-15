import Testing

@testable import FerrovisorKit

@Suite struct MenuTargetTests {
    /// Le cas du défaut : clavier rendu au Mac (plus de valeur focalisée), fenêtre Écran de « win »
    /// toujours clé, mais la liste a une autre VM (ou aucune) de sélectionnée.
    @Test func clavierRenduAuMacGardeLaVMDeLEcran() {
        var t = DisplayKeyTracker()
        t.register(window: 10, vm: "win", isKey: true)
        #expect(
            MenuTarget.resolve(focused: nil, keyDisplay: t.keyVM, coherenceActive: nil, selection: "autre")
                == "win")
        #expect(
            MenuTarget.resolve(focused: nil, keyDisplay: t.keyVM, coherenceActive: nil, selection: nil)
                == "win")
    }

    @Test func ordreDeResolution() {
        #expect(MenuTarget.resolve(focused: "a", keyDisplay: "b", coherenceActive: "c", selection: "d") == "a")
        #expect(MenuTarget.resolve(focused: nil, keyDisplay: "b", coherenceActive: "c", selection: "d") == "b")
        #expect(MenuTarget.resolve(focused: nil, keyDisplay: nil, coherenceActive: "c", selection: "d") == "c")
        #expect(MenuTarget.resolve(focused: nil, keyDisplay: nil, coherenceActive: nil, selection: "d") == "d")
        #expect(MenuTarget.resolve(focused: nil, keyDisplay: nil, coherenceActive: nil, selection: nil) == nil)
    }

    @Test func suiviDeLaFenetreCle() {
        var t = DisplayKeyTracker()
        #expect(t.keyVM == nil)
        t.register(window: 1, vm: "a", isKey: false)
        t.register(window: 2, vm: "b", isKey: false)
        #expect(t.keyVM == nil)
        t.becameKey(window: 2)
        #expect(t.keyVM == "b")
        // La fenêtre de la liste (non enregistrée) devient clé : plus de VM d'écran.
        t.resignedKey(window: 2)
        t.becameKey(window: 99)
        #expect(t.keyVM == nil)
        // Les notifications peuvent arriver dans l'autre ordre : le retrait d'une fenêtre qui
        // n'est plus clé ne touche pas la clé courante.
        t.becameKey(window: 1)
        t.resignedKey(window: 2)
        #expect(t.keyVM == "a")
        #expect(t.vm(forWindow: 2) == "b")
        #expect(t.vm(forWindow: nil) == nil)
        // Fermeture de la fenêtre clé.
        t.unregister(window: 1)
        #expect(t.keyVM == nil)
        #expect(t.vm(forWindow: 1) == nil)
    }

    @Test func fenetreEcranDejaCleQuandOnLEnregistre() {
        var t = DisplayKeyTracker()
        t.register(window: 5, vm: "win", isKey: true)
        #expect(t.keyVM == "win")
    }
}
