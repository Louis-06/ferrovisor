import CoreGraphics
import Testing

@testable import FerrovisorKit

private func win(
    _ id: UInt64, z: UInt32, x: Int32 = 0, y: Int32 = 0, w: UInt32 = 100, h: UInt32 = 50,
    kind: WinKind = .normal, fg: Bool = false, topmost: Bool = false, minimized: Bool = false
) -> WinInfo {
    WinInfo(
        id: id, pid: 1, title: "w\(id)", rect: PixelRect(x: x, y: y, width: w, height: h), z: z,
        kind: kind, owner: 0, topmost: topmost, foreground: fg, minimized: minimized)
}

private let layout = CoherenceLayout(
    screenFrame: CGRect(x: 0, y: 0, width: 1440, height: 900),
    framebuffer: PixelSize(width: 2880, height: 1800))

@Suite struct CoherenceLogicTests {
    @Test func tailleDuBureau() {
        #expect(
            CoherenceLayout.desktopSize(screenFrame: layout.screenFrame, backingScale: 2)
                == PixelSize(width: 2880, height: 1800))
    }

    @Test func cadreMacDUneFenetre() {
        // Fenêtre à (200,100) de 400×300 px : 100,50 pt ; y inversé (haut de l'écran = 900).
        let f = layout.macFrame(for: WinRect(x: 200, y: 100, width: 400, height: 300))
        #expect(f == CGRect(x: 100, y: 900 - 50 - 150, width: 200, height: 150))
        // Écran dont l'origine n'est pas (0,0).
        let l2 = CoherenceLayout(
            screenFrame: CGRect(x: 10, y: 20, width: 1000, height: 500),
            framebuffer: PixelSize(width: 1000, height: 500))
        #expect(
            l2.macFrame(for: WinRect(x: 0, y: 0, width: 1000, height: 500))
                == CGRect(x: 10, y: 20, width: 1000, height: 500))
    }

    @Test func pointSouris() {
        let p = layout.windowsPoint(forMac: CGPoint(x: 100, y: 850))
        #expect(p.x == 200 && p.y == 100)
        let out = layout.windowsPoint(forMac: CGPoint(x: -50, y: 5000))
        #expect(out.x == 0 && out.y == 0)
        let far = layout.windowsPoint(forMac: CGPoint(x: 9999, y: -9))
        #expect(far.x == 2879 && far.y == 1799)
    }

    @Test func zoneDeTravail() {
        // Barre des menus de 25 pt en haut, Dock de 60 pt en bas.
        let visible = CGRect(x: 0, y: 60, width: 1440, height: 900 - 25 - 60)
        #expect(
            layout.workArea(visibleFrame: visible) == WinRect(x: 0, y: 50, width: 2880, height: 1630))
        #expect(
            layout.workArea(visibleFrame: .zero) == WinRect(x: 0, y: 0, width: 2880, height: 1800))
        #expect(layout.displayScalePercent == 200)
    }

    @Test func niveauxEtSpecs() {
        #expect(CoherenceSpecs.level(kind: .menu, topmost: false) == .popUp)
        #expect(CoherenceSpecs.level(kind: .dialog, topmost: false) == .normal)
        #expect(CoherenceSpecs.level(kind: .normal, topmost: true) == .floating)
        let specs = CoherenceSpecs.specs(
            from: [win(2, z: 1), win(1, z: 0, kind: .menu), win(3, z: 2, minimized: true), win(4, z: 3, w: 0)],
            layout: layout)
        #expect(specs.map(\.id) == [1, 2])
        #expect(!specs[0].canBecomeKey && specs[1].canBecomeKey)
    }

    private func specs(_ ws: [WinInfo]) -> [WindowSpec] { CoherenceSpecs.specs(from: ws, layout: layout) }

    @Test func differences() {
        let a = specs([win(1, z: 0), win(2, z: 1), win(3, z: 2)])
        // Identique : rien à faire.
        #expect(CoherenceDiff.plan(old: a, new: a).isEmpty)
        // Disparition + déplacement + apparition au sommet.
        let b = specs([win(9, z: 0, fg: true), win(1, z: 1, x: 10), win(3, z: 2)])
        let p = CoherenceDiff.plan(old: a, new: b)
        #expect(p.created.map(\.id) == [9])
        #expect(p.updated.map(\.id) == [1])
        #expect(p.removed == [2])
        #expect(p.orderFront == [9])
        #expect(p.newForeground == 9)
    }

    @Test func ordreZ() {
        let a = specs([win(1, z: 0), win(2, z: 1), win(3, z: 2)])
        // 3 passe devant : de bas en haut 2, 1, 3 → on ramène 1 puis 3 au besoin.
        let b = specs([win(3, z: 0), win(1, z: 1), win(2, z: 2)])
        let p = CoherenceDiff.plan(old: a, new: b)
        #expect(p.orderFront.last == 3)
        #expect(p.orderFront.first != nil)
        // Le dessous inchangé n'est pas touché : 3 monte seule.
        let c = specs([win(3, z: 0), win(1, z: 1), win(2, z: 2)])
        let d = specs([win(1, z: 0), win(2, z: 1), win(3, z: 2)])
        let q = CoherenceDiff.plan(old: c, new: d)
        #expect(q.orderFront.contains(1))
        // Sans changement d'ordre ni de fenêtre : vide.
        #expect(CoherenceDiff.plan(old: a, new: a).orderFront.isEmpty)
    }

    @Test func raccourcisReserves() {
        #expect(CoherenceShortcuts.reservedByMac(keyCode: 0x0C, flags: [.command]))
        #expect(CoherenceShortcuts.reservedByMac(keyCode: 0x30, flags: [.command]))
        #expect(CoherenceShortcuts.reservedByMac(keyCode: 0x08, flags: [.command, .control]))
        #expect(!CoherenceShortcuts.reservedByMac(keyCode: 0x08, flags: [.command]))
        #expect(!CoherenceShortcuts.reservedByMac(keyCode: 0x0C, flags: []))
    }
}

@Suite struct CoherenceFlowTests {
    let t = PixelSize(width: 2880, height: 1800)
    let old = PixelSize(width: 1024, height: 768)

    @Test func entreeNominale() {
        var f = CoherenceFlow()
        f.begin(target: t, now: 0)
        #expect(f.poll(now: 1, frame: old, agentConnected: true) == nil)
        // La taille est atteinte : on attend qu'elle soit stable avant `coherence on`.
        #expect(f.poll(now: 2, frame: t, agentConnected: true) == nil)
        #expect(f.poll(now: 2.7, frame: t, agentConnected: true) == .sendEnable)
        #expect(f.poll(now: 3.0, frame: t, agentConnected: true) == nil)
        f.agentResult(ok: true, enabled: true, message: "")
        #expect(f.poll(now: 3.5, frame: t, agentConnected: true) == .activated)
        #expect(f.phase == .on)
        // Battement toutes les 2 s.
        #expect(f.poll(now: 4.0, frame: t, agentConnected: true) == nil)
        #expect(f.poll(now: 4.8, frame: t, agentConnected: true) == .sendEnable)
    }

    @Test func attendLeRedimensionnementEnVol() {
        var f = CoherenceFlow()
        f.begin(target: t, now: 0)
        #expect(f.poll(now: 1, frame: t, agentConnected: true, resizerBusy: true) == nil)
        #expect(f.poll(now: 3, frame: t, agentConnected: true, resizerBusy: true) == nil)
        #expect(f.poll(now: 3.1, frame: t, agentConnected: true) == .sendEnable)
    }

    @Test func tailleTardiveDeLaFenetreEcran() {
        var f = CoherenceFlow()
        f.begin(target: t, now: 0)
        #expect(f.poll(now: 1, frame: t, agentConnected: true) == nil)
        // Un redimensionnement antérieur arrive juste avant l'envoi : la stabilité repart.
        #expect(f.poll(now: 1.3, frame: old, agentConnected: true) == nil)
        #expect(f.poll(now: 1.6, frame: t, agentConnected: true) == nil)
        #expect(f.poll(now: 2.0, frame: t, agentConnected: true) == nil)
        #expect(f.poll(now: 2.3, frame: t, agentConnected: true) == .sendEnable)
    }

    @Test func resolutionChangeePendantL_entreeUneReprise() {
        var f = CoherenceFlow()
        f.begin(target: t, now: 0)
        _ = f.poll(now: 1, frame: t, agentConnected: true)
        #expect(f.poll(now: 1.7, frame: t, agentConnected: true) == .sendEnable)
        // Windows reprend 1024×768 : reprise une fois.
        #expect(f.poll(now: 2, frame: old, agentConnected: true) == nil)
        #expect(f.phase == .resizing)
        #expect(f.poll(now: 3, frame: t, agentConnected: true) == nil)
        #expect(f.poll(now: 3.7, frame: t, agentConnected: true) == .sendEnable)
        // Deuxième changement : abandon.
        if case .abort = f.poll(now: 4, frame: old, agentConnected: true) {
        } else {
            Issue.record("abandon attendu")
        }
    }

    @Test func resolutionChangeeEnModeEtabliUneReprise() {
        var f = CoherenceFlow()
        f.begin(target: t, now: 0)
        _ = f.poll(now: 1, frame: t, agentConnected: true)
        _ = f.poll(now: 1.7, frame: t, agentConnected: true)
        f.agentResult(ok: true, enabled: true, message: "")
        #expect(f.poll(now: 2, frame: t, agentConnected: true) == .activated)
        #expect(f.poll(now: 2.5, frame: old, agentConnected: true) == nil)
        #expect(f.poll(now: 5.6, frame: old, agentConnected: true) == nil)
        #expect(f.phase == .resizing)
        #expect(f.poll(now: 6, frame: t, agentConnected: true) == nil)
        #expect(f.poll(now: 6.7, frame: t, agentConnected: true) == .sendEnable)
    }

    @Test func accrocs() {
        var f = CoherenceFlow()
        f.begin(target: t, now: 0)
        if case .abort = f.poll(now: 16, frame: old, agentConnected: true) {} else { Issue.record("délai") }
        f.begin(target: t, now: 0)
        if case .abort = f.poll(now: 1, frame: t, agentConnected: false) {} else { Issue.record("agent") }
        f.begin(target: t, now: 0)
        _ = f.poll(now: 1, frame: t, agentConnected: true)
        _ = f.poll(now: 1.7, frame: t, agentConnected: true)
        f.agentResult(ok: false, enabled: false, message: "non")
        #expect(f.poll(now: 2, frame: t, agentConnected: true) == .abort("non"))
        // Sans réponse de l'agent.
        f.begin(target: t, now: 0)
        _ = f.poll(now: 1, frame: t, agentConnected: true)
        _ = f.poll(now: 1.7, frame: t, agentConnected: true)
        if case .abort = f.poll(now: 12.5, frame: t, agentConnected: true) {} else { Issue.record("silence") }
        // Bail perdu : l'agent annonce `enabled: false` en mode établi.
        f.begin(target: t, now: 0)
        _ = f.poll(now: 1, frame: t, agentConnected: true)
        _ = f.poll(now: 1.7, frame: t, agentConnected: true)
        f.agentResult(ok: true, enabled: true, message: "")
        _ = f.poll(now: 1.5, frame: t, agentConnected: true)
        f.agentResult(ok: true, enabled: false, message: "bail")
        if case .abort = f.poll(now: 2, frame: t, agentConnected: true) {} else { Issue.record("bail") }
        f.end()
        #expect(f.poll(now: 3, frame: t, agentConnected: true) == nil)
    }
}

@Suite("Zone utile de l'écran du Mac")
struct WorkAreaPolicyTests {
    let frame = CGRect(x: 0, y: 0, width: 1512, height: 982)

    @Test func visibleFrameNormale() {
        // Barre des menus 33 pt, Dock fixe de 48 pt en bas.
        let m = ScreenMetrics(
            frame: frame, visibleFrame: CGRect(x: 0, y: 48, width: 1512, height: 901))
        #expect(WorkAreaPolicy.usableFrame(m) == CGRect(x: 0, y: 48, width: 1512, height: 901))
    }

    @Test func barreDesMenusAbsenteDeVisibleFrame() {
        // Cas observé : visibleFrame (0, 48, 1512, 934) sans barre des menus, Dock en masquage
        // automatique. Haut = encoche/barre mesurée (33), bas = 0.
        let m = ScreenMetrics(
            frame: frame, visibleFrame: CGRect(x: 0, y: 48, width: 1512, height: 934),
            safeAreaTop: 32, menuBarHeight: 33, dockAutoHide: true)
        let u = WorkAreaPolicy.usableFrame(m)
        #expect(u == CGRect(x: 0, y: 0, width: 1512, height: 949))
        let layout = CoherenceLayout(
            screenFrame: frame, framebuffer: PixelSize(width: 3024, height: 1964))
        #expect(layout.workArea(metrics: m) == WinRect(x: 0, y: 66, width: 3024, height: 1898))
    }

    @Test func jamaisZeroEnHaut() {
        let m = ScreenMetrics(frame: frame, visibleFrame: frame)
        #expect(WorkAreaPolicy.usableFrame(m).maxY == frame.maxY - WorkAreaPolicy.minimumMenuBar)
    }

    @Test func dockFixeSansBarreDansVisibleFrame() {
        let m = ScreenMetrics(
            frame: frame, visibleFrame: CGRect(x: 0, y: 48, width: 1512, height: 934),
            menuBarHeight: 33)
        #expect(WorkAreaPolicy.usableFrame(m) == CGRect(x: 0, y: 48, width: 1512, height: 901))
    }

    @Test func dockLateralFixe() {
        let m = ScreenMetrics(
            frame: frame, visibleFrame: CGRect(x: 60, y: 0, width: 1452, height: 949),
            menuBarHeight: 33)
        #expect(WorkAreaPolicy.usableFrame(m) == CGRect(x: 60, y: 0, width: 1452, height: 949))
        let auto = ScreenMetrics(
            frame: frame, visibleFrame: CGRect(x: 60, y: 0, width: 1452, height: 949),
            menuBarHeight: 33, dockAutoHide: true)
        #expect(WorkAreaPolicy.usableFrame(auto) == CGRect(x: 0, y: 0, width: 1512, height: 949))
    }

    @Test func visibleFrameInvalide() {
        let m = ScreenMetrics(frame: frame, visibleFrame: .zero, menuBarHeight: 33)
        #expect(WorkAreaPolicy.usableFrame(m) == CGRect(x: 0, y: 0, width: 1512, height: 949))
    }
}

@Suite("Souris en Cohérence")
struct CoherencePointerTests {
    let layout = CoherenceLayout(
        screenFrame: CGRect(x: 0, y: 0, width: 1512, height: 982),
        framebuffer: PixelSize(width: 3024, height: 1964))

    @Test func coinsEtCentre() {
        // Origine Mac en bas à gauche, Windows en haut à gauche.
        #expect(layout.windowsPoint(forMac: CGPoint(x: 0, y: 982)) == (0, 0))
        #expect(layout.windowsPoint(forMac: CGPoint(x: 756, y: 491)) == (1512, 982))
        #expect(layout.windowsPoint(forMac: CGPoint(x: 1511.9, y: 0.1)) == (3023, 1963))
        #expect(layout.windowsPoint(forMac: CGPoint(x: 2000, y: -50)) == (3023, 1963))
    }

    @Test func pointeurSousLaBarreDesMenus() {
        // La barre des menus (33 pt) fait partie de l'écran Windows : y = 982 - 16 → pixel 32.
        #expect(layout.windowsPoint(forMac: CGPoint(x: 10, y: 966)).y == 32)
        // Même point dans une fenêtre Windows placée à y = 66 (sous la barre des menus).
        let f = layout.macFrame(for: WinRect(x: 0, y: 66, width: 100, height: 100))
        #expect(f.maxY == 949)
        #expect(layout.windowsPoint(forMac: CGPoint(x: 0, y: f.maxY)) == (0, 66))
    }

    @Test func appuiPrecedeDUnePosition() {
        var seq = PointerSequencer()
        // Appui : position (boutons inchangés) puis appui, à la même position.
        let down = seq.press(bit: 1, x: 10, y: 20)
        #expect(down == [PointerStep(x: 10, y: 20, buttons: 0), PointerStep(x: 10, y: 20, buttons: 1)])
        // Relâchement à une autre position : déplacement bouton maintenu, puis relâchement.
        let up = seq.release(bit: 1, x: 12, y: 21)
        #expect(up == [PointerStep(x: 12, y: 21, buttons: 1), PointerStep(x: 12, y: 21, buttons: 0)])
        #expect(seq.buttons == 0)
    }

    @Test func doubleClicOrdonne() {
        var seq = PointerSequencer()
        var all: [PointerStep] = []
        for _ in 0..<2 {
            all += seq.press(bit: 1, x: 5, y: 5)
            all += seq.release(bit: 1, x: 5, y: 5)
        }
        #expect(all.map(\.buttons) == [0, 1, 1, 0, 0, 1, 1, 0])
        #expect(all.allSatisfy { $0.x == 5 && $0.y == 5 })
    }

    @Test func relachementPerduCorrige() {
        var seq = PointerSequencer()
        _ = seq.press(bit: 1, x: 1, y: 1)
        // Déplacement sans bouton alors qu'on en croit un enfoncé : relâché explicitement.
        let moved = seq.move(x: 9, y: 9, dragged: false)
        #expect(moved == [PointerStep(x: 9, y: 9, buttons: 0)])
        #expect(seq.buttons == 0)
        // Appui reçu alors que le bouton est déjà enfoncé : relâchement, position, appui.
        _ = seq.press(bit: 1, x: 2, y: 2)
        let again = seq.press(bit: 1, x: 3, y: 3)
        #expect(again.map(\.buttons) == [0, 0, 1])
        // Glisser : le bouton reste enfoncé.
        let drag = seq.move(x: 4, y: 4, dragged: true)
        #expect(drag == [PointerStep(x: 4, y: 4, buttons: 1)])
        let released = seq.releaseAll(x: 4, y: 4)
        #expect(released == [PointerStep(x: 4, y: 4, buttons: 0)])
        let none = seq.releaseAll(x: 4, y: 4)
        #expect(none.isEmpty)
        // Relâchement sans appui : simple position.
        let stray = seq.release(bit: 4, x: 7, y: 7)
        #expect(stray == [PointerStep(x: 7, y: 7, buttons: 0)])
    }

    @Test func listesDansLeDesordreEcartees() {
        var gate = WindowsSeqGate()
        let r = [1, 3, 2, 3, 4].map { gate.accept(UInt64($0)) }
        #expect(r == [true, true, false, false, true])
    }

    @Test func fenetresFantomesPurgees() {
        let wanted = CoherenceSpecs.specs(from: [win(1, z: 0), win(3, z: 1)], layout: layout)
        #expect(CoherencePurge.ghosts(open: [UInt64(3), 2, 1, 9], wanted: wanted) == [2, 9])
        #expect(CoherencePurge.ghosts(open: [UInt64(1)], wanted: wanted).isEmpty)
    }

    @Test func changementDeCadreNeRecreePas() {
        let a = CoherenceSpecs.specs(from: [win(1, z: 0, x: 0), win(2, z: 1)], layout: layout)
        let b = CoherenceSpecs.specs(from: [win(2, z: 0), win(1, z: 1, x: 40, y: 10)], layout: layout)
        let plan = CoherenceDiff.plan(old: a, new: b)
        #expect(plan.created.isEmpty)
        #expect(plan.removed.isEmpty)
        #expect(plan.updated.map(\.id) == [1])
    }
}


@Suite struct GlobalPointerTests {
    /// Glisser une fenêtre Windows de 125 pt vers le haut : la NSWindow qui la reflète suit
    /// (cadre mis à jour en retard, et même dans le mauvais sens). Les points envoyés doivent
    /// suivre la souris, jamais le cadre.
    @Test func glisserSansDeriveMalgreLeCadreMouvant() {
        let screen = CGRect(x: 0, y: 0, width: 1512, height: 982)
        let layout = CoherenceLayout(
            screenFrame: screen, framebuffer: PixelSize(width: 3024, height: 1964))
        var windowFrame = CGRect(x: 100, y: 300, width: 800, height: 500)
        var sent: [(x: Int, y: Int)] = []
        // La souris monte de y = 817 à 942 (Mac, y vers le haut) = Quartz 165 -> 40.
        for step in 0...25 {
            let quartzY = 165.0 - Double(step) * 5
            let mac = GlobalPointer.macPoint(
                quartz: CGPoint(x: 750, y: quartzY), primaryHeight: screen.height)
            sent.append(layout.windowsPoint(forMac: mac))
            // Le cadre bouge entre deux événements (vers le bas et à droite, comme observé).
            windowFrame.origin.x += 1
            windowFrame.origin.y -= 4
        }
        #expect(sent.first! == (x: 1500, y: 330))
        #expect(sent.last! == (x: 1500, y: 80))
        for (a, b) in zip(sent, sent.dropFirst()) {
            #expect(b.x == a.x)
            #expect(b.y == a.y - 10)  // 5 pt = 10 px vers le haut, à chaque pas
        }
    }

    @Test func conversionQuartz() {
        let p = GlobalPointer.macPoint(quartz: CGPoint(x: 10, y: 0), primaryHeight: 982)
        #expect(p == CGPoint(x: 10, y: 982))
    }
}
