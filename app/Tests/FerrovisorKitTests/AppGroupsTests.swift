import Testing

@testable import FerrovisorKit
@testable import ProxyKit

private func win(
    _ id: UInt64, z: UInt32, exe: String = "", name: String = "", appId: String = "",
    kind: WinKind = .normal, owner: UInt64 = 0, minimized: Bool = false, fg: Bool = false
) -> WinInfo {
    WinInfo(
        id: id, pid: 1, title: "w\(id)", rect: PixelRect(x: 0, y: 0, width: 100, height: 100), z: z,
        kind: kind, owner: owner, topmost: false, foreground: fg, minimized: minimized,
        grab: PixelMargins(left: 0, top: 0, right: 0, bottom: 0), exePath: exe, appName: name,
        appId: appId)
}

private let notepad = #"C:\Windows\notepad.exe"#
private let edge = #"C:\Program Files\Edge\msedge.exe"#

@Suite struct AppGroupsTests {
    @Test func cleDApplication() {
        #expect(AppKey.key(appId: "A!B", exePath: notepad) == "id:A!B")
        #expect(AppKey.key(appId: "", exePath: #"C:\Windows\Notepad.EXE"#) == #"exe:c:\windows\notepad.exe"#)
        #expect(AppKey.key(appId: "", exePath: "") == nil)
    }

    @Test func regroupeParApplicationEtIgnoreLeReste() {
        let list = [
            win(1, z: 0, exe: notepad, name: "Bloc-notes"),
            win(2, z: 1, exe: notepad, kind: .menu),  // menu : ignoré
            win(3, z: 2),  // bureau, barre système : sans application
            win(4, z: 3, exe: edge, name: "Edge"),
            win(5, z: 4, exe: #"C:\WINDOWS\NOTEPAD.EXE"#, name: "Bloc-notes"),  // même exe, casse différente
            win(6, z: 5, exe: edge, kind: .tooltip),
            win(7, z: 6, exe: edge, kind: .popup),
        ]
        let groups = AppGrouping.groups(from: list)
        #expect(groups.map(\.name) == ["Bloc-notes", "Edge"])
        #expect(groups[0].windows.map(\.id) == [1, 5])
        #expect(groups[1].windows.map(\.id) == [4])
    }

    @Test func uneIconeParAppIdMemeAvecPlusieursExecutables() {
        // Deux fenêtres d'Edge dont l'une est une PWA (AppUserModelID propre) : deux applications.
        let list = [
            win(1, z: 0, exe: edge, name: "Edge", appId: "Chrome._crx_pwa"),
            win(2, z: 1, exe: edge, name: "Edge"),
            win(3, z: 2, exe: edge, name: "Edge", appId: "Chrome._crx_pwa"),
        ]
        let groups = AppGrouping.groups(from: list)
        #expect(groups.count == 2)
        #expect(groups[0].key == "id:Chrome._crx_pwa" && groups[0].windows.map(\.id) == [1, 3])
        #expect(groups[1].key.hasPrefix("exe:") && groups[1].windows.map(\.id) == [2])
    }

    @Test func ordreDesApplicationsParRecence() {
        let list = [
            win(1, z: 5, exe: "a.exe"), win(2, z: 1, exe: "b.exe"), win(3, z: 3, exe: "c.exe"),
        ]
        #expect(AppGrouping.groups(from: list).map(\.exePath) == ["b.exe", "c.exe", "a.exe"])
    }

    @Test func nomDApplication() {
        #expect(AppGrouping.displayName(names: ["", "  Bloc-notes "], exePath: notepad) == "Bloc-notes")
        #expect(AppGrouping.displayName(names: [""], exePath: notepad) == "notepad")
        #expect(AppGrouping.displayName(names: [], exePath: "/usr/bin/tool.exe") == "tool")
        #expect(AppGrouping.displayName(names: [], exePath: "") == "Application Windows")
    }

    @Test func fenetreAActiverEtRestauration() {
        let g = AppGrouping.groups(from: [
            win(1, z: 4, exe: notepad, minimized: true),
            win(2, z: 2, exe: notepad),
            win(3, z: 1, exe: notepad, minimized: true),
        ])[0]
        // La plus haute non réduite l'emporte sur une réduite plus haute.
        #expect(g.activationTarget() == ActivationTarget(id: 2, restore: false))
        let tout = AppGrouping.groups(from: [
            win(1, z: 4, exe: notepad, minimized: true), win(3, z: 1, exe: notepad, minimized: true),
        ])[0]
        // Tout est réduit : la plus récente (z le plus petit), à restaurer.
        #expect(tout.activationTarget() == ActivationTarget(id: 3, restore: true))
        #expect(AppGroup(key: "k", name: "n", exePath: "", appId: "", windows: []).activationTarget() == nil)
    }

    @Test func dialoguesPasDansLeMenuEtFermesEnPremier() {
        let g = AppGrouping.groups(from: [
            win(10, z: 0, exe: notepad, kind: .dialog, owner: 11),
            win(11, z: 1, exe: notepad),
            win(12, z: 2, exe: notepad),
        ])[0]
        #expect(g.menuWindows.map(\.id) == [11, 12])
        #expect(g.closeOrder == [10, 11, 12])
        // Le dialogue est la fenêtre du dessus : c'est elle qu'on ramène devant.
        #expect(g.activationTarget()?.id == 10)
        guard case .state(let name, let windows) = g.proxyCommand() else {
            Issue.record("état attendu")
            return
        }
        #expect(name == "notepad")
        #expect(windows.map(\.id) == [11, 12])
        // La fenêtre « frontmost » du menu est celle que l'icône activerait.
        #expect(windows.filter(\.frontmost).map(\.id) == [])
    }

    @Test func seulDialogueDansLeMenu() {
        let g = AppGrouping.groups(from: [win(10, z: 0, exe: notepad, kind: .dialog, owner: 99)])[0]
        #expect(g.menuWindows.map(\.id) == [10])
    }
}

@Suite struct ProxyPlannerTests {
    @Test func lanceApresLeDelaiEtQuandLIconeEstLa() {
        var p = ProxyPlanner()
        #expect(p.step(now: 0, present: ["a"], iconReady: ["a"]) == [])  // trop tôt
        #expect(p.step(now: 0.2, present: ["a"], iconReady: ["a"]) == [])
        #expect(p.step(now: 0.35, present: ["a"], iconReady: ["a"]) == [.launch("a")])
        #expect(p.step(now: 0.5, present: ["a"], iconReady: ["a"]) == [])  // une seule fois
    }

    @Test func attendLIconeMaisPasIndefiniment() {
        var p = ProxyPlanner()
        #expect(p.step(now: 0, present: ["a"], iconReady: []) == [])
        #expect(p.step(now: 1.0, present: ["a"], iconReady: []) == [])
        #expect(p.step(now: 1.6, present: ["a"], iconReady: []) == [.launch("a")])
    }

    @Test func fenetreQuiClignoteSansIcone() {
        var p = ProxyPlanner()
        #expect(p.step(now: 0, present: ["a"], iconReady: ["a"]) == [])
        #expect(p.step(now: 0.1, present: [], iconReady: ["a"]) == [])
        // Disparue plus de `quitGrace` avant d'avoir eu un relais : on oublie, le minuteur repart.
        #expect(p.step(now: 2.0, present: [], iconReady: ["a"]) == [])
        #expect(p.step(now: 2.1, present: ["a"], iconReady: ["a"]) == [])
        #expect(p.step(now: 2.5, present: ["a"], iconReady: ["a"]) == [.launch("a")])
    }

    @Test func arretApresLeDelaiDeGrace() {
        var p = ProxyPlanner()
        _ = p.step(now: 0, present: ["a", "b"], iconReady: ["a", "b"])
        #expect(p.step(now: 0.4, present: ["a", "b"], iconReady: ["a", "b"]) == [.launch("a"), .launch("b")])
        // « a » perd ses fenêtres un instant (remplacement de fenêtre) : pas d'arrêt.
        #expect(p.step(now: 1.0, present: ["b"], iconReady: ["a", "b"]) == [])
        #expect(p.step(now: 1.5, present: ["a", "b"], iconReady: ["a", "b"]) == [])
        #expect(p.step(now: 2.0, present: ["b"], iconReady: ["a", "b"]) == [])
        #expect(p.step(now: 3.3, present: ["b"], iconReady: ["a", "b"]) == [.quit("a")])
        #expect(p.running == ["b"])
    }

    @Test func relaisTueParLUtilisateurPasRelance() {
        var p = ProxyPlanner()
        _ = p.step(now: 0, present: ["a"], iconReady: ["a"])
        _ = p.step(now: 0.4, present: ["a"], iconReady: ["a"])
        p.exited("a")
        #expect(p.step(now: 1, present: ["a"], iconReady: ["a"]) == [])
        #expect(p.step(now: 5, present: ["a"], iconReady: ["a"]) == [])
        // Les fenêtres se ferment : l'application repart de zéro.
        _ = p.step(now: 6, present: [], iconReady: ["a"])
        _ = p.step(now: 8, present: [], iconReady: ["a"])
        _ = p.step(now: 9, present: ["a"], iconReady: ["a"])
        #expect(p.step(now: 9.4, present: ["a"], iconReady: ["a"]) == [.launch("a")])
    }

    @Test func plafondEtArretGeneral() {
        var p = ProxyPlanner()
        p.maxProxies = 2
        _ = p.step(now: 0, present: ["a", "b", "c"], iconReady: ["a", "b", "c"])
        #expect(
            p.step(now: 0.4, present: ["a", "b", "c"], iconReady: ["a", "b", "c"])
                == [.launch("a"), .launch("b")])
        #expect(p.stopAll() == ["a", "b"])
        #expect(p.running.isEmpty)
    }
}
