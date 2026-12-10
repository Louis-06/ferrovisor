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
        #expect(f.poll(now: 2, frame: t, agentConnected: true) == .sendEnable)
        #expect(f.poll(now: 2.5, frame: t, agentConnected: true) == nil)
        f.agentResult(ok: true, enabled: true, message: "")
        #expect(f.poll(now: 3, frame: t, agentConnected: true) == .activated)
        #expect(f.phase == .on)
        // Battement toutes les 2 s.
        #expect(f.poll(now: 3.5, frame: t, agentConnected: true) == nil)
        #expect(f.poll(now: 4.1, frame: t, agentConnected: true) == .sendEnable)
    }

    @Test func accrocs() {
        var f = CoherenceFlow()
        f.begin(target: t, now: 0)
        if case .abort = f.poll(now: 16, frame: old, agentConnected: true) {} else { Issue.record("délai") }
        f.begin(target: t, now: 0)
        if case .abort = f.poll(now: 1, frame: t, agentConnected: false) {} else { Issue.record("agent") }
        f.begin(target: t, now: 0)
        _ = f.poll(now: 1, frame: t, agentConnected: true)
        f.agentResult(ok: false, enabled: false, message: "non")
        #expect(f.poll(now: 2, frame: t, agentConnected: true) == .abort("non"))
        // Sans réponse de l'agent.
        f.begin(target: t, now: 0)
        _ = f.poll(now: 1, frame: t, agentConnected: true)
        if case .abort = f.poll(now: 12, frame: t, agentConnected: true) {} else { Issue.record("silence") }
        // Bail perdu : l'agent annonce `enabled: false` en mode établi.
        f.begin(target: t, now: 0)
        _ = f.poll(now: 1, frame: t, agentConnected: true)
        f.agentResult(ok: true, enabled: true, message: "")
        _ = f.poll(now: 1.5, frame: t, agentConnected: true)
        f.agentResult(ok: true, enabled: false, message: "bail")
        if case .abort = f.poll(now: 2, frame: t, agentConnected: true) {} else { Issue.record("bail") }
        f.end()
        #expect(f.poll(now: 3, frame: t, agentConnected: true) == nil)
    }
}
