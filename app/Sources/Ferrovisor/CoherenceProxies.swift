import AppKit
import FerrovisorKit
import ProxyKit

// Relais du Dock de la Cohérence (phase 6b) : une application Windows ouverte = une icône dans le
// Dock du Mac. Ce gestionnaire génère les bundles relais, les lance et les arrête, et dialogue
// avec eux (socket Unix, `ProxyKit`). La logique de décision est pure et testée
// (`fv_core::logic::app_groups` en Rust, `ProxyKit`) ; ici, le système.

@MainActor
final class CoherenceProxies {
    let vm: String
    /// Événement d'un relais : (clé d'application, événement).
    var onEvent: ((String, ProxyEvent) -> Void)?

    private let support: URL
    private let executable: URL?
    private let executableDigest: String
    private let socketPath: String
    private var server: UnixServer?
    private let planner = ProxyPlanner()
    private var groups: [String: AppGroupInfo] = [:]
    private var order: [String] = []
    private var icons: [String: Data] = [:]
    /// Connexions identifiées (après `hello`), et celles qui attendent leur `hello`.
    private var connections: [String: UnixConnection] = [:]
    private var pending: [ObjectIdentifier: UnixConnection] = [:]
    private var apps: [String: NSRunningApplication] = [:]
    private var lastSent: [String: ProxyCommand] = [:]
    /// Relais dont l'arrêt est demandé (leur disparition est normale).
    private var quitting: Set<String> = []
    /// Relais en cours de lancement dont l'application a disparu entre-temps.
    private var cancelled: Set<String> = []
    private var launching: Set<String> = []

    private static let debug = ProcessInfo.processInfo.environment["FV_DEBUG_COHERENCE"] == "1"

    init(vm: String) {
        self.vm = vm
        support = ProxyPaths.supportDirectory()
        executable = Self.proxyExecutable()
        executableDigest =
            executable.flatMap { try? Data(contentsOf: $0) }.map(ProxyBundle.sha256Hex) ?? ""
        socketPath = ProxyPaths.socketPath(
            support: support, pid: ProcessInfo.processInfo.processIdentifier)
    }

    /// `false` : pas d'exécutable relais (build de développement) ; la Cohérence marche sans
    /// icônes du Dock.
    var isAvailable: Bool { executable != nil && server != nil }

    /// Exécutable commun des relais : `Ferrovisor.app/Contents/Helpers/FerrovisorAppProxy`, ou
    /// (développement) `FV_PROXY_EXE`, ou à côté de l'exécutable.
    static func proxyExecutable() -> URL? {
        var candidates: [URL] = []
        if let env = ProcessInfo.processInfo.environment["FV_PROXY_EXE"] {
            candidates.append(URL(fileURLWithPath: env))
        }
        candidates.append(
            Bundle.main.bundleURL.appendingPathComponent("Contents/Helpers/\(ProxyBundle.executableName)"))
        if let exe = Bundle.main.executableURL {
            candidates.append(
                exe.deletingLastPathComponent().appendingPathComponent(ProxyBundle.executableName))
        }
        return candidates.first { FileManager.default.isExecutableFile(atPath: $0.path) }
    }

    func start() {
        guard executable != nil, server == nil else { return }
        do {
            let s = try UnixServer(path: socketPath)
            s.start { [weak self] connection in
                Task { @MainActor in self?.accept(connection) }
            }
            server = s
            // Les relais sont des .app : pas d'indexation Spotlight du dossier.
            let root = support.appendingPathComponent("AppProxies", isDirectory: true)
            try? FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
            let marker = root.appendingPathComponent(".metadata_never_index")
            if !FileManager.default.fileExists(atPath: marker.path) {
                FileManager.default.createFile(atPath: marker.path, contents: Data())
            }
        } catch {
            CoherenceController.trace("relais du Dock indisponibles (socket) : \(error)")
        }
    }

    /// VM supprimée : ses relais du Dock partent avec elle (ils sont recréés au besoin).
    static func removeBundles(of vm: String) {
        try? FileManager.default.removeItem(at: ProxyPaths.proxiesDirectory(support: ProxyPaths.supportDirectory(), vm: vm))
    }

    // MARK: Connexions

    private func accept(_ connection: UnixConnection) {
        let id = ObjectIdentifier(connection)
        pending[id] = connection
        connection.startReading(
            onLine: { [weak self] line in
                guard let event = ProxyWire.decode(ProxyEvent.self, line: line) else { return }
                Task { @MainActor in self?.receive(event, from: connection) }
            },
            onClose: { [weak self] in
                Task { @MainActor in self?.closed(connection) }
            })
    }

    private func receive(_ event: ProxyEvent, from connection: UnixConnection) {
        if case .hello(let key, let pid) = event {
            pending[ObjectIdentifier(connection)] = nil
            // Un relais obsolète (même clé) est remplacé.
            if let old = connections[key], old !== connection { old.closeAfterPosts() }
            connections[key] = connection
            if let app = NSRunningApplication(processIdentifier: pid) { apps[key] = app }
            CoherenceController.trace("relais « \(groups[key]?.name ?? key) » connecté (pid \(pid))")
            sendIcon(key)
            sendState(key, force: true)
            return
        }
        guard let key = connections.first(where: { $0.value === connection })?.key else { return }
        onEvent?(key, event)
    }

    private func closed(_ connection: UnixConnection) {
        pending[ObjectIdentifier(connection)] = nil
        guard let key = connections.first(where: { $0.value === connection })?.key else { return }
        connections[key] = nil
        lastSent[key] = nil
        apps[key] = nil
        if quitting.remove(key) == nil {
            // Disparu sans qu'on l'ait demandé (arrêt forcé) : pas de relance immédiate.
            planner.exited(key: key)
        }
    }

    // MARK: Applications

    func group(for key: String) -> AppGroupInfo? { groups[key] }

    func runningApplication(for key: String) -> NSRunningApplication? { apps[key] }

    /// Nouvelle liste d'applications (après chaque liste de fenêtres de l'agent).
    func update(groups list: [AppGroupInfo], now: Double) {
        groups = Dictionary(list.map { ($0.key, $0) }, uniquingKeysWith: { a, _ in a })
        order = list.map(\.key)
        pump(now: now)
        for key in connections.keys { sendState(key, force: false) }
    }

    func setIcon(appId: String, exePath: String, png: Data) {
        guard let key = appKey(appId: appId, exePath: exePath), icons[key] != png,
            icons[key] != nil || icons.count < 256
        else { return }
        icons[key] = png
        sendIcon(key)
    }

    /// Décisions dépendant du temps (délais de lancement et d'arrêt) : à appeler régulièrement.
    func pump(now: Double) {
        guard server != nil else { return }
        let actions = planner.step(now: now, present: order, iconReady: Array(icons.keys))
        for action in actions {
            switch action {
            case .launch(let key): launch(key)
            case .quit(let key): quit(key)
            }
        }
    }

    private func sendState(_ key: String, force: Bool) {
        guard let group = groups[key], let connection = connections[key] else { return }
        let command = group.proxyCommand()
        if !force && lastSent[key] == command { return }
        lastSent[key] = command
        connection.post(command)
    }

    /// PNG de l'icône d'une application, gardé à côté de ses bundles (`AppProxies/<vm>/<hash>.png`).
    private func iconFile(_ key: String) -> URL {
        ProxyPaths.proxiesDirectory(support: support, vm: vm)
            .appendingPathComponent("\(ProxyBundle.hash(key: key)).png")
    }

    private func sendIcon(_ key: String) {
        guard let png = icons[key], let connection = connections[key] else { return }
        // Écrit à côté du bundle : sert aussi de cache lisible (et au relais d'adopter l'icône).
        let file = iconFile(key)
        try? FileManager.default.createDirectory(
            at: file.deletingLastPathComponent(), withIntermediateDirectories: true)
        if (try? png.write(to: file, options: .atomic)) != nil {
            connection.post(ProxyCommand.icon(path: file.path))
        }
    }

    // MARK: Lancement et arrêt

    private func launch(_ key: String) {
        guard let group = groups[key], let executable, !launching.contains(key) else {
            planner.exited(key: key)
            return
        }
        launching.insert(key)
        cancelled.remove(key)
        let png = icons[key]
        let cachedIcon = iconFile(key)
        let support = self.support
        let vm = self.vm
        let digest = executableDigest
        let name = group.name
        Task.detached(priority: .utility) {
            let url = ProxyBundle.bundleURL(support: support, vm: vm, key: key, name: name)
            // Sans icône reçue, on reprend le PNG gardé à côté des bundles (session précédente).
            let png = png ?? (try? Data(contentsOf: cachedIcon))
            let iconDigest = png.map(ProxyBundle.sha256Hex) ?? ""
            let spec = ProxyBundle.Spec(
                vm: vm, key: key, name: name, iconDigest: iconDigest, executableDigest: digest)
            var failure: String?
            if !ProxyBundle.isCurrent(at: url, spec) {
                do {
                    try ProxyBundle.write(spec, support: support, executable: executable, icon: png)
                } catch {
                    failure = "bundle : \(error)"
                }
            }
            // Bundles obsolètes (ancien `<hash>.app`, ancien nom) : nettoyés avant le lancement.
            ProxyBundle.removeStale(support: support, vm: vm, key: key, keep: url)
            await self.launched(key, url: url, failure: failure)
        }
    }

    private func launched(_ key: String, url: URL, failure: String?) {
        launching.remove(key)
        if cancelled.remove(key) != nil || groups[key] == nil || server == nil {
            planner.exited(key: key)
            return
        }
        if let failure {
            CoherenceController.trace("relais « \(key) » non lancé : \(failure)")
            planner.exited(key: key)
            return
        }
        let configuration = NSWorkspace.OpenConfiguration()
        configuration.activates = false  // jamais voler le focus à Ferrovisor
        configuration.addsToRecentItems = false
        configuration.arguments = ProxyConfig(
            socketPath: socketPath, key: key, parentPID: ProcessInfo.processInfo.processIdentifier
        ).arguments
        NSWorkspace.shared.openApplication(at: url, configuration: configuration) {
            [weak self] app, error in
            Task { @MainActor in
                guard let self else { return }
                if let app { self.apps[key] = app }
                if let error {
                    CoherenceController.trace("relais « \(key) » : lancement refusé : \(error)")
                    self.planner.exited(key: key)
                } else if self.cancelled.remove(key) != nil {
                    self.quit(key)
                }
            }
        }
    }

    private func quit(_ key: String) {
        if launching.contains(key) {
            cancelled.insert(key)
            return
        }
        quitting.insert(key)
        let app = apps[key]
        connections[key]?.post(ProxyCommand.quit)
        // Filet : un relais qui n'obéit pas est arrêté.
        Task { @MainActor [weak self] in
            try? await Task.sleep(for: .seconds(1.5))
            if let app, !app.isTerminated { app.forceTerminate() }
            self?.quitting.remove(key)
        }
    }

    /// Fin de la Cohérence : tous les relais quittent, la socket disparaît.
    func stop() {
        let keys = planner.stopAll()
        let running = apps
        for key in keys {
            quitting.insert(key)
            connections[key]?.post(ProxyCommand.quit)
        }
        for c in connections.values { c.closeAfterPosts() }
        for c in pending.values { c.closeAfterPosts() }
        connections = [:]
        pending = [:]
        server?.stop()
        server = nil
        groups = [:]
        order = []
        icons = [:]
        lastSent = [:]
        apps = [:]
        cancelled.formUnion(launching)
        // Filet : un relais qui n'a pas quitté de lui-même (socket fermée) est arrêté.
        Task { @MainActor in
            try? await Task.sleep(for: .seconds(1.5))
            for (_, app) in running where !app.isTerminated { app.forceTerminate() }
        }
    }
}

extension AppGroupInfo {
    /// État envoyé au relais.
    func proxyCommand() -> ProxyCommand {
        let frontmost = activation?.id
        let list = menuWindows.map {
            ProxyWindow(id: $0.id, title: $0.title, minimized: $0.minimized, frontmost: $0.id == frontmost)
        }
        return .state(name: name, windows: list)
    }
}
