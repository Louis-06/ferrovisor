import AppKit
import XCTest

@testable import FerrovisorKit

final class AppLifecycleTests: XCTestCase {
    func testGraceStartsAfterExportAndDeliveries() {
        var t = DeliveryTracker()
        let start = Date(timeIntervalSinceReferenceDate: 0)
        func at(_ s: TimeInterval) -> Date { start.addingTimeInterval(s) }

        XCTAssertFalse(t.shouldDiscard(exportRunning: true, now: at(0), grace: 120))
        XCTAssertFalse(t.shouldDiscard(exportRunning: true, now: at(500), grace: 120))
        t.begin()
        XCTAssertFalse(t.shouldDiscard(exportRunning: false, now: at(900), grace: 120))
        t.end()
        XCTAssertFalse(t.shouldDiscard(exportRunning: false, now: at(905), grace: 120))
        XCTAssertFalse(t.shouldDiscard(exportRunning: false, now: at(1000), grace: 120))
        // Une livraison passée entre deux sondages relance le délai.
        t.begin()
        t.end()
        XCTAssertFalse(t.shouldDiscard(exportRunning: false, now: at(1100), grace: 120))
        XCTAssertTrue(t.shouldDiscard(exportRunning: false, now: at(1220), grace: 120))
    }

    func testAbandonedDragIsDiscarded() {
        var t = DeliveryTracker()
        let start = Date(timeIntervalSinceReferenceDate: 0)
        XCTAssertFalse(t.shouldDiscard(exportRunning: false, now: start, grace: 120))
        XCTAssertTrue(
            t.shouldDiscard(exportRunning: false, now: start.addingTimeInterval(120), grace: 120))
    }

    func testLazyItemsAreRecognisedWithoutReadingThem() {
        // Presse-papiers privé : jamais celui du Mac.
        let pb = NSPasteboard.withUniqueName()
        defer { pb.releaseGlobally() }
        pb.clearContents()
        pb.setString("texte", forType: .string)
        XCTAssertFalse(LazyClipboard.isMarked(pb))
        let item = NSPasteboardItem()
        LazyClipboard.mark(item)
        pb.clearContents()
        pb.writeObjects([item])
        XCTAssertTrue(LazyClipboard.isMarked(pb))
    }

    func testAlertQueueShowsOneAtATimeWithoutRepeats() {
        var q = AlertQueue()
        XCTAssertEqual(q.push("a"), "a")
        XCTAssertNil(q.push("a"))
        XCTAssertNil(q.push("b"))
        XCTAssertNil(q.push("b"))
        XCTAssertEqual(q.dismissed(), "b")
        XCTAssertNil(q.dismissed())
        XCTAssertEqual(q.push("a"), "a")
    }

    func testListPollingSlowsOnlyWhenIdleAndHidden() {
        XCTAssertEqual(PollPolicy.listInterval(idle: true, hidden: true), 15)
        XCTAssertEqual(PollPolicy.listInterval(idle: false, hidden: true), 2)
        XCTAssertEqual(PollPolicy.listInterval(idle: true, hidden: false), 2)
    }

    @MainActor
    func testVisibilityGateWakesOnReturnAndOnCancel() async {
        let gate = VisibilityGate()
        await gate.waitUntilVisible()

        gate.set(false)
        let back = Task { await gate.waitUntilVisible() }
        await Task.yield()
        gate.set(true)
        await back.value

        gate.set(false)
        let cancelled = Task { await gate.waitUntilVisible() }
        await Task.yield()
        cancelled.cancel()
        await cancelled.value
    }

    func testPurgeKeepsRecentCaptures() throws {
        let folder = FileManager.default.temporaryDirectory
            .appendingPathComponent("fv-test-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: folder) }
        let file = folder.appendingPathComponent("a.pcapng")
        try Data([0]).write(to: file)

        CaptureLogic.purgeTemporaryCaptures(in: folder)
        XCTAssertTrue(FileManager.default.fileExists(atPath: file.path))
        CaptureLogic.purgeTemporaryCaptures(in: folder, now: Date().addingTimeInterval(90_000))
        XCTAssertFalse(FileManager.default.fileExists(atPath: file.path))
    }
}
