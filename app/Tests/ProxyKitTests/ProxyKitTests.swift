import AppKit
import Foundation
import ImageIO
import Testing

@testable import ProxyKit

private func tempDir() -> URL {
    let url = FileManager.default.temporaryDirectory.appendingPathComponent(
        "fvproxy-\(UUID().uuidString.prefix(8))", isDirectory: true)
    try? FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
    return url
}

/// Petit PNG valide de `n` px (rouge).
private func samplePNG(_ n: Int = 64) -> Data {
    let ctx = CGContext(
        data: nil, width: n, height: n, bitsPerComponent: 8, bytesPerRow: 0,
        space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    ctx.setFillColor(CGColor(red: 1, green: 0, blue: 0, alpha: 1))
    ctx.fill(CGRect(x: 0, y: 0, width: n, height: n))
    return IconFile.scaledPNG(ctx.makeImage()!, pixels: n)!
}

@Suite struct ProxyIPCTests {
    @Test func messagesAllerRetour() throws {
        let events: [ProxyEvent] = [
            .hello(key: #"exe:c:\x y.exe"#, pid: 42), .activate, .window(id: 7), .close(id: 8), .quit,
        ]
        for e in events {
            let line = try #require(ProxyWire.encode(e))
            #expect(line.last == 0x0A)
            #expect(!line.dropLast().contains(0x0A))
            #expect(ProxyWire.decode(ProxyEvent.self, line: line.dropLast()) == e)
        }
        let commands: [ProxyCommand] = [
            .state(
                name: "Bloc\nnotes « é »",
                windows: [ProxyWindow(id: 1, title: "a\nb", minimized: true, frontmost: false)]),
            .icon(path: "/tmp/x y.png"), .quit,
        ]
        for c in commands {
            let line = try #require(ProxyWire.encode(c))
            #expect(!line.dropLast().contains(0x0A))
            #expect(ProxyWire.decode(ProxyCommand.self, line: line.dropLast()) == c)
        }
        #expect(ProxyWire.decode(ProxyEvent.self, line: Data("pas du json".utf8)) == nil)
    }

    @Test func decoupeEnLignes() {
        var b = LineBuffer()
        #expect(b.append(Data("ab".utf8)).isEmpty)
        #expect(b.append(Data("c\nde".utf8)).map { String(decoding: $0, as: UTF8.self) } == ["abc"])
        #expect(b.append(Data("f\n\n\ng\n".utf8)).map { String(decoding: $0, as: UTF8.self) } == ["def", "g"])
        // Ligne démesurée : abandonnée, la suivante passe.
        var big = LineBuffer()
        let junk = Data(repeating: 0x61, count: LineBuffer.maxLine + 10)
        #expect(big.append(junk).isEmpty)
        #expect(big.append(Data("\nok\n".utf8)).map { String(decoding: $0, as: UTF8.self) } == ["ok"])
    }

    @Test func argumentsDuRelais() {
        let c = ProxyConfig(socketPath: "/a b/s.sock", key: "id:X!Y", parentPID: 99)
        #expect(ProxyConfig.parse(c.arguments) == c)
        #expect(ProxyConfig.parse(["--socket", "s"]) == nil)
        #expect(ProxyConfig.parse(["--socket", "s", "--key", "k", "--parent", "0"]) == nil)
        #expect(ProxyConfig.parse([]) == nil)
    }

    @Test func cheminsDeSocketEtDeRelais() {
        let support = URL(fileURLWithPath: "/Users/x/Library/Application Support/Ferrovisor")
        #expect(
            ProxyPaths.socketPath(support: support, pid: 123)
                == "/Users/x/Library/Application Support/Ferrovisor/run/coherence-123.sock")
        // Trop long pour sun_path : repli dans le dossier temporaire.
        let long = URL(fileURLWithPath: "/" + String(repeating: "a", count: 120))
        let tmp = URL(fileURLWithPath: "/tmp/t")
        #expect(ProxyPaths.socketPath(support: long, pid: 5, temporary: tmp) == "/tmp/t/fv-5.sock")
        #expect(ProxyPaths.slug("win11 test/é") == "win11-test--")
        #expect(ProxyPaths.slug("///") == "vm")
        #expect(
            ProxyPaths.proxiesDirectory(support: support, vm: "win11").path
                == support.path + "/AppProxies/win11")
    }

    @Test func socketUnixAllerRetour() async throws {
        let dir = tempDir()
        defer { try? FileManager.default.removeItem(at: dir) }
        let path = dir.appendingPathComponent("run/s.sock").path
        let server = try UnixServer(path: path)
        defer { server.stop() }
        let attrs = try FileManager.default.attributesOfItem(atPath: path)
        #expect((attrs[.posixPermissions] as? Int) == 0o600)

        let received = Box<[ProxyEvent]>([])
        let serverClosed = Box(false)
        let commands = Box<[ProxyCommand]>([])
        server.start { conn in
            conn.startReading(
                onLine: { line in
                    guard let e = ProxyWire.decode(ProxyEvent.self, line: line) else { return }
                    received.modify { $0.append(e) }
                    if case .hello = e { conn.send(ProxyCommand.icon(path: "/x.png")) }
                },
                onClose: { serverClosed.set(true) })
        }
        let client = try connectUnix(path: path)
        client.startReading(
            onLine: { line in
                if let c = ProxyWire.decode(ProxyCommand.self, line: line) { commands.modify { $0.append(c) } }
            },
            onClose: {})
        client.send(ProxyEvent.hello(key: "k", pid: 1))
        client.send(ProxyEvent.activate)
        client.send(ProxyEvent.quit)
        try await wait { received.value.count == 3 && commands.value.count == 1 }
        #expect(received.value == [.hello(key: "k", pid: 1), .activate, .quit])
        #expect(commands.value == [.icon(path: "/x.png")])
        // Fermeture du client : le serveur le voit.
        client.close()
        try await wait { serverClosed.value }
        #expect(client.send(Data("x".utf8)) == false)
    }

    @Test func envoisDifferesPuisFermeture() async throws {
        let dir = tempDir()
        defer { try? FileManager.default.removeItem(at: dir) }
        let path = dir.appendingPathComponent("s.sock").path
        let server = try UnixServer(path: path)
        defer { server.stop() }
        server.start { conn in
            conn.startReading(onLine: { _ in }, onClose: {})
            for i in 0..<50 { conn.post(ProxyCommand.icon(path: "/\(i).png")) }
            conn.closeAfterPosts()
        }
        let commands = Box<[ProxyCommand]>([])
        let closed = Box(false)
        let client = try connectUnix(path: path)
        client.startReading(
            onLine: { line in
                if let c = ProxyWire.decode(ProxyCommand.self, line: line) { commands.modify { $0.append(c) } }
            },
            onClose: { closed.set(true) })
        try await wait { closed.value }
        #expect(commands.value == (0..<50).map { .icon(path: "/\($0).png") })
    }

    @Test func connexionRefuseeSansServeur() {
        let dir = tempDir()
        defer { try? FileManager.default.removeItem(at: dir) }
        #expect(throws: UnixSocketError.self) { try connectUnix(path: dir.appendingPathComponent("rien.sock").path) }
        let long = "/" + String(repeating: "a", count: 200)
        #expect(throws: UnixSocketError.pathTooLong) { try connectUnix(path: long) }
    }
}

final class Box<T>: @unchecked Sendable {
    private let lock = NSLock()
    private var v: T
    init(_ v: T) { self.v = v }
    var value: T { lock.lock(); defer { lock.unlock() }; return v }
    func set(_ new: T) { lock.lock(); v = new; lock.unlock() }
    func modify(_ f: (inout T) -> Void) { lock.lock(); f(&v); lock.unlock() }
}

func wait(timeout: Double = 5, _ condition: @Sendable () -> Bool) async throws {
    let end = Date().addingTimeInterval(timeout)
    while !condition() {
        if Date() > end { Issue.record("délai dépassé"); return }
        try await Task.sleep(for: .milliseconds(20))
    }
}

@Suite struct ProxyBundleTests {
    private let support = URL(fileURLWithPath: "/S/Ferrovisor")
    private func spec(name: String = "Bloc-notes", icon: String = "abc") -> ProxyBundle.Spec {
        ProxyBundle.Spec(vm: "win11", key: #"exe:c:\windows\notepad.exe"#, name: name, iconDigest: icon, executableDigest: "d1")
    }

    @Test func cheminEtIdentifiantStables() {
        let a = ProxyBundle.bundleURL(support: support, vm: "win11", key: "exe:x", name: "Bloc-notes")
        let b = ProxyBundle.bundleURL(support: support, vm: "win11", key: "exe:x", name: "Bloc-notes")
        #expect(a == b)
        let hash = ProxyBundle.hash(key: "exe:x")
        #expect(hash.count == 16)
        // Dossier stable par hash, bundle nommé d'après l'application (le Dock affiche ce nom).
        #expect(a.path == "/S/Ferrovisor/AppProxies/win11/\(hash)/Bloc-notes.app")
        #expect(
            ProxyBundle.appDirectory(support: support, vm: "win11", key: "exe:x")
                == a.deletingLastPathComponent())
        // Le nom change : même dossier, autre fichier.
        let renamed = ProxyBundle.bundleURL(support: support, vm: "win11", key: "exe:x", name: "Notepad")
        #expect(renamed.deletingLastPathComponent() == a.deletingLastPathComponent() && renamed != a)
        #expect(ProxyBundle.bundleURL(support: support, vm: "win11", key: "exe:y", name: "Bloc-notes") != a)
        #expect(ProxyBundle.bundleURL(support: support, vm: "autre", key: "exe:x", name: "Bloc-notes") != a)
        let id = ProxyBundle.identifier(vm: "win 11", key: "exe:x")
        #expect(id == "io.github.ferrovisor.proxy.win-11.\(hash)")
    }

    @Test func nomDeFichierNettoye() {
        #expect(ProxyBundle.fileName(forName: "Explorateur de fichiers") == "Explorateur de fichiers")
        #expect(ProxyBundle.fileName(forName: "A/B: C\\D") == "A-B- C-D")
        #expect(ProxyBundle.fileName(forName: "  .caché  ") == "caché")
        #expect(ProxyBundle.fileName(forName: "Mon  \n  App.app") == "Mon App")
        #expect(ProxyBundle.fileName(forName: "") == "Application Windows")
        #expect(ProxyBundle.fileName(forName: " ... ") == "Application Windows")
        #expect(ProxyBundle.fileName(forName: String(repeating: "é", count: 300)).count == 100)
        #expect(ProxyBundle.fileName(forName: "Microsoft Edge") == "Microsoft Edge")
    }

    @Test func infoPlist() throws {
        let s = spec(name: "Bloc <notes> & « é »")
        let plist = try #require(
            PropertyListSerialization.propertyList(from: ProxyBundle.infoPlist(s), format: nil)
                as? [String: Any])
        #expect(plist["CFBundleName"] as? String == "Bloc <notes> & « é »")
        #expect(plist["CFBundleDisplayName"] as? String == "Bloc <notes> & « é »")
        #expect(plist["CFBundleExecutable"] as? String == "FerrovisorAppProxy")
        #expect(plist["CFBundleIdentifier"] as? String == ProxyBundle.identifier(vm: "win11", key: s.key))
        #expect(plist["LSUIElement"] as? Bool == false)
        #expect(plist["CFBundlePackageType"] as? String == "APPL")
        #expect(plist["CFBundleIconFile"] as? String == "AppIcon")
        let sans = try #require(
            PropertyListSerialization.propertyList(from: ProxyBundle.infoPlist(spec(icon: "")), format: nil)
                as? [String: Any])
        #expect(sans["CFBundleIconFile"] == nil)
    }

    @Test func icnsContientLesTroisTailles() throws {
        let icns = try #require(IconFile.icns(fromPNG: samplePNG(64)))
        #expect(String(decoding: icns.prefix(4), as: UTF8.self) == "icns")
        let total = icns.subdata(in: 4..<8).reduce(0) { $0 << 8 | Int($1) }
        #expect(total == icns.count)
        for code in ["ic07", "ic08", "ic09"] {
            #expect(icns.range(of: Data(code.utf8)) != nil)
        }
        // ImageIO relit le fichier.
        let src = try #require(CGImageSourceCreateWithData(icns as CFData, nil))
        #expect(CGImageSourceGetCount(src) >= 3)
        #expect(IconFile.icns(fromPNG: Data("pas un png".utf8)) == nil)
    }

    @Test func empaquetageIcns() {
        let out = IconFile.pack([("ic08", Data([1, 2, 3]))])
        #expect(Array(out) == Array("icns".utf8) + [0, 0, 0, 19] + Array("ic08".utf8) + [0, 0, 0, 11, 1, 2, 3])
    }

    @Test func ecritureDuBundleSigneEtReconnu() throws {
        let dir = tempDir()
        defer { try? FileManager.default.removeItem(at: dir) }
        // Exécutable factice : une copie de /usr/bin/true (signable).
        let exe = dir.appendingPathComponent("FerrovisorAppProxy")
        try FileManager.default.copyItem(atPath: "/usr/bin/true", toPath: exe.path)
        let s = spec()
        let url = try ProxyBundle.write(s, support: dir, executable: exe, icon: samplePNG())
        #expect(url == ProxyBundle.bundleURL(support: dir, vm: "win11", key: s.key, name: s.name))
        #expect(url.lastPathComponent == "Bloc-notes.app")
        let fm = FileManager.default
        #expect(fm.isExecutableFile(atPath: url.appendingPathComponent("Contents/MacOS/FerrovisorAppProxy").path))
        #expect(fm.fileExists(atPath: url.appendingPathComponent("Contents/Resources/AppIcon.icns").path))
        #expect(ProxyBundle.isCurrent(at: url, s))
        // Signature ad hoc valide.
        let check = Process()
        check.executableURL = URL(fileURLWithPath: "/usr/bin/codesign")
        check.arguments = ["--verify", "--strict", url.path]
        check.standardError = FileHandle.nullDevice
        try check.run()
        check.waitUntilExit()
        #expect(check.terminationStatus == 0)
        // Un changement (nom, icône, exécutable) rend le bundle obsolète ; l'écriture le remplace.
        #expect(!ProxyBundle.isCurrent(at: url, spec(name: "Autre nom")))
        #expect(!ProxyBundle.isCurrent(at: url, spec(icon: "autre")))
        var neuf = s
        neuf.executableDigest = "d2"
        #expect(!ProxyBundle.isCurrent(at: url, neuf))
        let again = try ProxyBundle.write(neuf, support: dir, executable: exe, icon: samplePNG())
        #expect(again == url && ProxyBundle.isCurrent(at: url, neuf))
        // Aucun reste temporaire à côté.
        let siblings = try fm.contentsOfDirectory(atPath: url.deletingLastPathComponent().path)
        #expect(siblings.filter { $0.hasSuffix(".tmp") }.isEmpty)
        #expect(!ProxyBundle.isCurrent(at: dir.appendingPathComponent("absent.app"), s))
        // Renommage : nouveau fichier dans le même dossier, l'ancien disparaît ; l'ancien format
        // `<hash>.app` est nettoyé aussi.
        let legacy = ProxyBundle.appDirectory(support: dir, vm: "win11", key: s.key)
            .deletingLastPathComponent()
            .appendingPathComponent("\(ProxyBundle.hash(key: s.key)).app")
        try fm.createDirectory(at: legacy, withIntermediateDirectories: true)
        let renamed = try ProxyBundle.write(
            spec(name: "Notepad"), support: dir, executable: exe, icon: samplePNG())
        #expect(renamed.lastPathComponent == "Notepad.app" && renamed.deletingLastPathComponent() == url.deletingLastPathComponent())
        #expect(!fm.fileExists(atPath: url.path))
        #expect(!fm.fileExists(atPath: legacy.path))
        #expect(fm.fileExists(atPath: renamed.path))
        #expect(throws: ProxyBundle.BuildError.noExecutable) {
            try ProxyBundle.write(s, support: dir, executable: dir.appendingPathComponent("rien"), icon: nil)
        }
    }
}
