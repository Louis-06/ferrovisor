import XCTest

@testable import FerrovisorKit

final class UnexpectedStopTests: XCTestCase {
    func testNoticeOnlyForStoppedVmWithDetail() {
        let log = "/tmp/x.fvm/logs/vmm.log"
        let n = UnexpectedStop.notice(state: .stopped, detail: "vCPU 0 : boum", log: log)
        XCTAssertEqual(n?.title, "La machine virtuelle s'est arrêtée de façon inattendue")
        XCTAssertEqual(n?.detail, "vCPU 0 : boum")
        XCTAssertEqual(n?.log, URL(fileURLWithPath: log))
    }

    func testNoNoticeWhenRunningOrNormalShutdown() {
        let log = "/tmp/x.fvm/logs/vmm.log"
        // En marche ou en cours de démarrage : jamais.
        for s in [VmState.running, .starting, .stopping] {
            XCTAssertNil(UnexpectedStop.notice(state: s, detail: "x", log: log), "\(s)")
        }
        // Extinction normale de Windows ou arrêt demandé : le cœur ne renvoie rien.
        XCTAssertNil(UnexpectedStop.notice(state: .stopped, detail: nil, log: nil))
        XCTAssertNil(UnexpectedStop.notice(state: .stopped, detail: "", log: log))
        XCTAssertNil(UnexpectedStop.notice(state: .stopped, detail: "x", log: nil))
    }
}
