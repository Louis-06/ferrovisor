import CoreGraphics
import Foundation
import Testing

@testable import FerrovisorKit

// Les règles du mode Cohérence, du redimensionnement, des groupes d'applications et des
// transferts de fichiers sont testées en Rust (`fv_core::logic`, dont des références figées
// produites par l'ancien code Swift). Ces tests vérifient la traversée de la frontière UniFFI et
// les enveloppes Swift (CGRect, PixelSize), avec les mêmes valeurs qu'avant.

@Suite struct CoherenceBindingTests {
    let layout = CoherenceLayout(
        screenFrame: CGRect(x: 0, y: 0, width: 1440, height: 900),
        framebuffer: PixelSize(width: 2880, height: 1800))

    @Test func tailleDuBureau() {
        #expect(
            CoherenceLayout.desktopSize(screenFrame: layout.screenFrame, backingScale: 2)
                == PixelSize(width: 2880, height: 1800))
    }

    @Test func cadreMacEtPointWindows() {
        let f = layout.macFrame(for: PixelRect(x: 200, y: 100, width: 400, height: 300))
        #expect(f == CGRect(x: 100, y: 900 - 50 - 150, width: 200, height: 150))
        let p = layout.windowsPoint(forMac: CGPoint(x: 100, y: 900 - 50))
        #expect(p.x == 200 && p.y == 100)
        #expect(layout.windowsPoint(forMac: CGPoint(x: -50, y: 5000)) == WinPoint(x: 0, y: 0))
        #expect(layout.displayScalePercent == 200)
        let g = layout.macFrame(
            for: PixelRect(x: 200, y: 100, width: 400, height: 300),
            grab: PixelMargins(left: 8, top: 0, right: 8, bottom: 8))
        #expect(g.insets == GrabInsetsInfo(left: 4, top: 0, right: 4, bottom: 4))
        #expect(g.frame == CGRect(x: 96, y: 696, width: 208, height: 154))
    }

    @Test func zoneDeTravailSansBarreNiDock() {
        let m = ScreenMetricsInfo(
            frame: layout.screenFrame, visibleFrame: CGRect(x: 0, y: 70, width: 1440, height: 800))
        #expect(layout.workArea(metrics: m) == PixelRect(x: 0, y: 60, width: 2880, height: 1600))
    }

    @Test func planDesFenetres() {
        func win(_ id: UInt64, z: UInt32) -> WinInfo {
            WinInfo(
                id: id, pid: 1, title: "w\(id)", rect: PixelRect(x: 0, y: 0, width: 200, height: 100), z: z,
                kind: .normal, owner: 0, topmost: false, foreground: id == 1, minimized: false,
                grab: PixelMargins(left: 0, top: 0, right: 0, bottom: 0), exePath: "", appName: "", appId: "")
        }
        let first = coherenceSpecs(windows: [win(1, z: 0), win(2, z: 1)], layout: layout.info)
        let plan = coherencePlan(old: [], new: first)
        #expect(plan.created.map(\.id) == [1, 2] && plan.removed.isEmpty)
        let second = coherenceSpecs(windows: [win(2, z: 0)], layout: layout.info)
        #expect(coherencePlan(old: first, new: second).removed == [1])
        #expect(coherenceGhosts(open: [1, 2, 9], wanted: second) == [1, 9])
    }

    @Test func deroulementDeLEntree() {
        let flow = CoherenceFlow()
        let target = DisplaySize(width: 2880, height: 1800)
        flow.begin(target: target, now: 0)
        #expect(flow.phase() == .resizing && flow.isActive())
        #expect(flow.poll(now: 1, frame: target, agentConnected: true, resizerBusy: false) == nil)
        #expect(flow.poll(now: 2, frame: target, agentConnected: true, resizerBusy: false) == .sendEnable)
        flow.agentResult(ok: true, enabled: true, message: "")
        #expect(flow.poll(now: 3, frame: target, agentConnected: true, resizerBusy: false) == .activated)
        flow.end()
        #expect(!flow.isActive())
    }

    @Test func sequenceSouris() {
        let pointer = PointerSequencer()
        #expect(pointer.press(bit: 1, x: 10, y: 20).last == PointerStepInfo(x: 10, y: 20, buttons: 1))
        #expect(pointer.buttons() == 1)
        #expect(pointer.releaseAll(x: 10, y: 20).last == PointerStepInfo(x: 10, y: 20, buttons: 0))
        let relay = DragRelay()
        relay.press(bit: 1)
        #expect(relay.isActive() && relay.acceptDrag(stamp: 1) && !relay.acceptDrag(stamp: 1))
    }

    @Test func redimensionnementParLeChemin() {
        let driver = ResizeDriver(remembered: .agent, virtioOnly: false, pixelLimit: nil)
        driver.attach(now: 0, agentConnected: true, failures: 0)
        driver.want(size: DisplaySize(width: 1600, height: 900), now: 0)
        let frame = FrameSize(width: 1280, height: 720, resizeCount: 0)
        var action: ResizeActionInfo?
        for i in 1...4 where action == nil {
            action = driver.tick(
                now: Double(i) * 0.3, frame: frame, agentConnected: true, failures: 0, virtioOnly: false,
                allowsReduction: true)
        }
        #expect(action == .sendAgent(size: DisplaySize(width: 1600, height: 900)))
        #expect(!driver.takeNotes().isEmpty)
        #expect(driver.takeNotes().isEmpty)
        #expect(driver.remembered() == .agent && driver.isBusy())
    }

    @Test func groupesEtRelais() {
        let w = WinInfo(
            id: 7, pid: 1, title: "Note", rect: PixelRect(x: 0, y: 0, width: 10, height: 10), z: 0,
            kind: .normal, owner: 0, topmost: false, foreground: true, minimized: false,
            grab: PixelMargins(left: 0, top: 0, right: 0, bottom: 0),
            exePath: "C:\\Windows\\Notepad.EXE", appName: "", appId: "")
        let groups = appGroups(windows: [w])
        #expect(groups.count == 1 && groups[0].key == "exe:c:\\windows\\notepad.exe")
        #expect(groups[0].name == "Notepad" && groups[0].activation == ActivationInfo(id: 7, restore: false))
        #expect(appKey(appId: "", exePath: "") == nil)
        let planner = ProxyPlanner()
        #expect(planner.step(now: 0, present: [groups[0].key], iconReady: [groups[0].key]).isEmpty)
        #expect(planner.step(now: 1, present: [groups[0].key], iconReady: [groups[0].key]) == [.launch(key: groups[0].key)])
    }

    @Test func masquageDesFenetresDeLApp() {
        let hider = AppWindowHider()
        let one = SavedWindowInfo(id: 1, alpha: 1, ignoresMouse: false)
        #expect(hider.hide(windows: [one]) == [1] && hider.isHiding())
        #expect(hider.hide(windows: [one]).isEmpty)
        #expect(hider.restore() == [one] && !hider.isHiding())
    }

    @Test func presseEtTransferts() {
        let sync = ClipboardSyncState(initialChangeCount: 5)
        #expect(sync.localChange(changeCount: 5, text: "x", files: []) == nil)
        #expect(sync.localChange(changeCount: 6, text: "x", files: ["/tmp/a.txt"]) == .files(paths: ["/tmp/a.txt"]))
        sync.recordOwnWrite(changeCount: 7)
        #expect(sync.localChange(changeCount: 7, text: "y", files: []) == nil)
        #expect(sync.localChange(changeCount: 8, text: "y", files: []) == .text(text: "y"))
        #expect(transferSizeText(bytes: 1_500_000) == "1,5 Mo")
        #expect(transferShouldPrecopy(totalSize: 1000) && !transferShouldPrecopy(totalSize: 10_000_000_000))
        #expect(transferFailureAlert(message: "annulé") == nil)
        #expect(transferProgressTitle(count: 3).contains("3 éléments"))
        let drag = DragOutState()
        drag.mouseDown()
        #expect(drag.mouseDragged(inside: false))
        drag.probeSent(seq: 4)
        #expect(drag.answered(seq: 4, hasFiles: true) == .beginSession)
    }

    @Test func textesDeCaptureViaLaLiaison() {
        #expect(captureTone(verdict: "pass", proto: "TLS") == .secure)
        #expect(captureGrouped(n: 1_234_567) == "1\u{202F}234\u{202F}567")
        #expect(captureExportName(target: "Capture · app3d") == "capture-capture-app3d.pcapng")
    }
}
