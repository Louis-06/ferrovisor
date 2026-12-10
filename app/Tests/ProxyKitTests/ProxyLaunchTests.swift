import AppKit
import Foundation
import Testing

@testable import ProxyKit

/// Essai d'intégration du relais (sans VM) : génère un vrai bundle avec l'exécutable
/// `FerrovisorAppProxy`, le lance, vérifie qu'il apparaît (NSRunningApplication, activation
/// régulière = icône du Dock), qu'il se présente, reçoit son état puis quitte proprement ; et qu'il
/// quitte de lui-même quand le processus parent disparaît.
///
/// Demande une session graphique et l'exécutable construit : à lancer avec
/// `FV_PROXY_EXE=$(swift build --show-bin-path --package-path app)/FerrovisorAppProxy` après
/// `swift build --product FerrovisorAppProxy`. Ignoré sinon.
@Suite(.serialized)
struct ProxyLaunchTests {
    /// `NSRunningApplication.isTerminated` n'est pas mis à jour sans boucle d'exécution principale :
    /// on sonde le processus.
    private static func gone(_ pid: pid_t) -> Bool {
        kill(pid, 0) != 0 && errno == ESRCH
    }

    static let exe: URL? = {
        guard let p = ProcessInfo.processInfo.environment["FV_PROXY_EXE"],
            FileManager.default.isExecutableFile(atPath: p)
        else { return nil }
        return URL(fileURLWithPath: p)
    }()

    private struct Launched {
        var app: NSRunningApplication
        var connection: UnixConnection
        var hello: Box<ProxyEvent?>
        var events: Box<[ProxyEvent]>
        var server: UnixServer
        var dir: URL
        var spec: ProxyBundle.Spec
        var bundle: URL
    }

    private func launch(parentPID: Int32) async throws -> Launched? {
        guard let exe = Self.exe else { return nil }
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent(
            "fvp-\(UUID().uuidString.prefix(6))", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let socket = ProxyPaths.socketPath(support: dir, pid: parentPID)
        let server = try UnixServer(path: socket)
        let hello = Box<ProxyEvent?>(nil)
        let events = Box<[ProxyEvent]>([])
        let conn = Box<UnixConnection?>(nil)
        server.start { c in
            conn.set(c)
            c.startReading(
                onLine: { line in
                    guard let e = ProxyWire.decode(ProxyEvent.self, line: line) else { return }
                    if case .hello = e { hello.set(e) } else { events.modify { $0.append(e) } }
                }, onClose: {})
        }
        let key = "exe:c:\\fake\\app-\(UUID().uuidString.prefix(6)).exe"
        let spec = ProxyBundle.Spec(
            vm: "essai", key: key, name: "Application factice", iconDigest: "x", executableDigest: "y")
        let bundle = try ProxyBundle.write(
            spec, support: dir, executable: exe, icon: nil)
        let config = NSWorkspace.OpenConfiguration()
        config.activates = false
        config.addsToRecentItems = false
        config.arguments = ProxyConfig(socketPath: socket, key: key, parentPID: parentPID).arguments
        let app = try await NSWorkspace.shared.openApplication(at: bundle, configuration: config)
        try await wait(timeout: 15) { hello.value != nil && conn.value != nil }
        guard let connection = conn.value else { return nil }
        return Launched(
            app: app, connection: connection, hello: hello, events: events, server: server,
            dir: dir, spec: spec, bundle: bundle)
    }

    @Test(.enabled(if: ProxyLaunchTests.exe != nil))
    func lanceApparaitEtQuitteProprement() async throws {
        let me = ProcessInfo.processInfo.processIdentifier
        guard let l = try await launch(parentPID: me) else { return }
        defer {
            l.server.stop()
            try? FileManager.default.removeItem(at: l.dir)
        }
        // Il apparaît comme une application ordinaire (icône du Dock), avec le bon identifiant.
        let running = try #require(NSRunningApplication(processIdentifier: l.app.processIdentifier))
        #expect(running.bundleIdentifier == ProxyBundle.identifier(vm: "essai", key: l.spec.key))
        #expect(running.activationPolicy == .regular)
        #expect(running.localizedName == "Application factice")
        if case .hello(let key, let pid) = l.hello.value {
            #expect(key == l.spec.key && pid == running.processIdentifier)
        } else {
            Issue.record("hello attendu")
        }
        // Il n'a pas pris l'activation en démarrant (on ne vole jamais le focus).
        #expect(!running.isActive || NSWorkspace.shared.frontmostApplication?.processIdentifier == running.processIdentifier)
        // État et icône acceptés sans erreur ; il reste en vie.
        l.connection.send(
            ProxyCommand.state(
                name: "Application factice",
                windows: [ProxyWindow(id: 1, title: "Fenêtre 1", minimized: false, frontmost: true)]))
        try await Task.sleep(for: .milliseconds(300))
        #expect(!Self.gone(running.processIdentifier))
        // Un clic sur l'icône (ici : activation du relais) est transmis à l'app.
        try await Task.sleep(for: .milliseconds(800))
        running.activate()
        try await wait(timeout: 5) { l.events.value.contains(.activate) }
        #expect(l.events.value.contains(.activate))
        // Arrêt demandé : il quitte.
        l.connection.send(ProxyCommand.quit)
        let pid = running.processIdentifier
        try await wait(timeout: 10) { Self.gone(pid) }
        #expect(Self.gone(pid))
    }

    @Test(.enabled(if: ProxyLaunchTests.exe != nil))
    func quitteQuandLeParentDisparait() async throws {
        let parent = Process()
        parent.executableURL = URL(fileURLWithPath: "/bin/sleep")
        parent.arguments = ["120"]
        try parent.run()
        guard let l = try await launch(parentPID: parent.processIdentifier) else {
            parent.terminate()
            return
        }
        defer {
            l.server.stop()
            try? FileManager.default.removeItem(at: l.dir)
        }
        let running = try #require(NSRunningApplication(processIdentifier: l.app.processIdentifier))
        #expect(!Self.gone(running.processIdentifier))
        parent.terminate()
        parent.waitUntilExit()
        let pid = running.processIdentifier
        try await wait(timeout: 10) { Self.gone(pid) }
        #expect(Self.gone(pid))
    }

    @Test(.enabled(if: ProxyLaunchTests.exe != nil))
    func quitteQuandLaConnexionTombe() async throws {
        let me = ProcessInfo.processInfo.processIdentifier
        guard let l = try await launch(parentPID: me) else { return }
        defer {
            l.server.stop()
            try? FileManager.default.removeItem(at: l.dir)
        }
        let running = try #require(NSRunningApplication(processIdentifier: l.app.processIdentifier))
        l.connection.close()
        let pid = running.processIdentifier
        try await wait(timeout: 10) { Self.gone(pid) }
        #expect(Self.gone(pid))
    }
}
