import XCTest

@testable import FerrovisorKit

final class InstallProgressTests: XCTestCase {
    func testLabels() {
        XCTAssertNil(InstallProgress.label(.none))
        XCTAssertNil(InstallProgress.label(.pending))
        XCTAssertTrue(InstallProgress.label(.installing)?.hasPrefix("Installation de Windows en cours") == true)
        XCTAssertTrue(InstallProgress.label(.finalizing)?.hasPrefix("Finalisation") == true)
    }

    func testFinishOnlyWhenStoppedAndFinalizing() {
        func go(_ p: InstallPhase, _ s: VmState, tried: Bool = false, busy: Bool = false) -> Bool {
            InstallProgress.shouldFinish(phase: p, state: s, alreadyTried: tried, busy: busy)
        }
        XCTAssertTrue(go(.finalizing, .stopped))
        // Un arrêt forcé ou une installation interrompue n'éjecte jamais.
        XCTAssertFalse(go(.pending, .stopped))
        XCTAssertFalse(go(.installing, .running))
        XCTAssertFalse(go(.none, .stopped))
        // Une seule tentative, et jamais pendant une autre opération.
        XCTAssertFalse(go(.finalizing, .stopped, tried: true))
        XCTAssertFalse(go(.finalizing, .stopped, busy: true))
        XCTAssertFalse(go(.finalizing, .running))
    }

    func testToolsMediaLockedDuringInstall() {
        XCTAssertFalse(InstallProgress.locksToolsMedia(.none))
        for phase in [InstallPhase.pending, .installing, .finalizing] {
            XCTAssertTrue(InstallProgress.locksToolsMedia(phase))
        }
    }
}
