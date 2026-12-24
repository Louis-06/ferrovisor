import XCTest

@testable import FerrovisorKit

final class Gpu3dFlowTests: XCTestCase {
    func testToggleActions() {
        XCTAssertEqual(
            Gpu3dFlow.toggleAction(turningOn: true, secureBoot: true, driverInstalled: false),
            .confirmSecureBootCut)
        XCTAssertEqual(
            Gpu3dFlow.toggleAction(turningOn: true, secureBoot: false, driverInstalled: false),
            .enable(cutSecureBoot: false))
        XCTAssertEqual(
            Gpu3dFlow.toggleAction(turningOn: false, secureBoot: false, driverInstalled: true),
            .confirmUninstall)
        XCTAssertEqual(
            Gpu3dFlow.toggleAction(turningOn: false, secureBoot: false, driverInstalled: false),
            .disable)
    }

    func testToggleEnabledRules() {
        func on(_ state: VmState, installed: Bool = false, phase: Gpu3dPhase = .none, idle: Bool = true, host: Bool = true) -> Bool {
            Gpu3dFlow.toggleEnabled(isOn: true, state: state, driverInstalled: installed, phase: phase, idle: idle, hostAvailable: host)
        }
        func off(_ state: VmState, phase: Gpu3dPhase = .none, idle: Bool = true, host: Bool = true) -> Bool {
            Gpu3dFlow.toggleEnabled(isOn: false, state: state, driverInstalled: false, phase: phase, idle: idle, hostAvailable: host)
        }
        // 3D active : on peut la couper VM arrêtée, ou en marche si le pilote est dans Windows.
        XCTAssertTrue(on(.stopped))
        XCTAssertTrue(on(.running, installed: true))
        XCTAssertFalse(on(.running, installed: false))
        // Jamais pendant une opération automatique ni une autre opération de l'app.
        for p in [Gpu3dPhase.installing, .verifying, .uninstalling] {
            XCTAssertFalse(on(.stopped, installed: true, phase: p))
            XCTAssertFalse(off(.stopped, phase: p))
        }
        XCTAssertFalse(on(.stopped, idle: false))
        // Pendant l'attente (armé, VM arrêtée) on peut encore annuler.
        XCTAssertTrue(on(.stopped, phase: .pending))
        // Activer : VM arrêtée et pile 3D présente.
        XCTAssertTrue(off(.stopped))
        XCTAssertFalse(off(.running))
        XCTAssertFalse(off(.stopped, host: false))
    }

    func testShouldRunOnceWhenRunningWithAgent() {
        func go(_ phase: Gpu3dPhase, _ state: VmState = .running, agent: Bool = true, tried: Bool = false, busy: Bool = false) -> Bool {
            Gpu3dFlow.shouldRun(phase: phase, state: state, agentConnected: agent, alreadyTried: tried, busy: busy)
        }
        for p in [Gpu3dPhase.pending, .installing, .verifying, .uninstalling] {
            XCTAssertTrue(go(p), "\(p)")
            XCTAssertFalse(go(p, .stopped))
            XCTAssertFalse(go(p, agent: false))
            XCTAssertFalse(go(p, tried: true))
            XCTAssertFalse(go(p, busy: true))
        }
        XCTAssertFalse(go(.none))
        XCTAssertFalse(go(.failed), "un échec ne se relance pas tout seul")
    }

    func testSecureBootRestoreOffer() {
        XCTAssertTrue(Gpu3dFlow.offersSecureBootRestore(restoreFlag: true, secureBoot: false, gpu3d: false, state: .stopped))
        XCTAssertFalse(Gpu3dFlow.offersSecureBootRestore(restoreFlag: false, secureBoot: false, gpu3d: false, state: .stopped))
        XCTAssertFalse(Gpu3dFlow.offersSecureBootRestore(restoreFlag: true, secureBoot: true, gpu3d: false, state: .stopped))
        XCTAssertFalse(Gpu3dFlow.offersSecureBootRestore(restoreFlag: true, secureBoot: false, gpu3d: true, state: .stopped))
        XCTAssertFalse(Gpu3dFlow.offersSecureBootRestore(restoreFlag: true, secureBoot: false, gpu3d: false, state: .running))
    }

    func testDriverLineAndTexts() {
        XCTAssertNil(Gpu3dFlow.driverLine(gpu3d: false, driverInstalled: true, phase: .none))
        XCTAssertNil(Gpu3dFlow.driverLine(gpu3d: true, driverInstalled: false, phase: .installing))
        XCTAssertEqual(Gpu3dFlow.driverLine(gpu3d: true, driverInstalled: true, phase: .none), "Pilote 3D : installé dans Windows")
        XCTAssertEqual(Gpu3dFlow.driverLine(gpu3d: true, driverInstalled: false, phase: .failed), "Pilote 3D : pas encore installé")
        XCTAssertTrue(Gpu3dFlow.secureBootDialogMessage.contains("Mode test"))
        XCTAssertTrue(Gpu3dFlow.secureBootDialogMessage.contains("Secure Boot sera donc coupé"))
        XCTAssertTrue(Gpu3dFlow.uninstallDialogMessage(running: false).contains("va démarrer"))
        XCTAssertFalse(Gpu3dFlow.uninstallDialogMessage(running: true).contains("va démarrer"))
    }
}

final class Gpu3dAttemptTests: XCTestCase {
    func testAttemptForgottenWhenVmStops() {
        XCTAssertFalse(Gpu3dFlow.forgetsAttempt(phase: .installing, state: .running))
        XCTAssertTrue(Gpu3dFlow.forgetsAttempt(phase: .installing, state: .stopped))
        XCTAssertTrue(Gpu3dFlow.forgetsAttempt(phase: .failed, state: .running))
    }
}
