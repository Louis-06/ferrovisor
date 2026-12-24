import AppKit
import ProxyKit

/// Le relais a son propre bundle, sans `.lproj` : il choisit lui-même sa langue.
private func tr(_ fr: String, _ en: String) -> String {
    Locale.preferredLanguages.first?.hasPrefix("fr") == true ? fr : en
}

// Relais du Dock (phase 6b). Ce processus n'a aucune fenêtre : il donne à une application
// Windows son icône dans le Dock et dans ⌘Tab, son menu du Dock (fenêtres, Fermer), et transmet
// à Ferrovisor ce que l'utilisateur fait avec (clic, ⌘Q). Ferrovisor possède les fenêtres : le
// relais ne prend donc jamais l'activation de lui-même, et la rend aussitôt à Ferrovisor
// quand on clique sur son icône.
//
// Il quitte (jamais d'icône orpheline) quand : Ferrovisor le lui demande, la connexion tombe,
// ou le processus Ferrovisor disparaît.

/// Entrée de menu à fermeture.
final class ActionItem: NSMenuItem {
    private let handler: () -> Void

    init(_ title: String, key: String = "", handler: @escaping () -> Void) {
        self.handler = handler
        super.init(title: title, action: #selector(fire), keyEquivalent: key)
        target = self
    }

    required init(coder: NSCoder) { fatalError("init(coder:) non pris en charge") }

    @objc private func fire() { handler() }
}

@MainActor
final class ProxyDelegate: NSObject, NSApplicationDelegate {
    private let config: ProxyConfig
    private var connection: UnixConnection?
    private var name = ""
    private var windows: [ProxyWindow] = []
    private var exiting = false
    private let started = Date()
    private var lastActivate = Date.distantPast
    private var parentWatch: DispatchSourceProcess?
    private var connectDeadline: Task<Void, Never>?

    init(config: ProxyConfig) {
        self.config = config
        super.init()
    }

    // MARK: Cycle de vie

    func applicationDidFinishLaunching(_ notification: Notification) {
        // Icône du bundle (même chose que le Dock lit ; posée aussi ici au cas où le Dock ait
        // gardé en cache l'icône d'une version précédente du bundle).
        if let url = Bundle.main.url(forResource: "AppIcon", withExtension: "icns"),
            let image = NSImage(contentsOf: url)
        {
            NSApp.applicationIconImage = image
        }
        name = Bundle.main.object(forInfoDictionaryKey: "CFBundleName") as? String ?? "Application"
        buildMenus()
        watchParent()
        connect()
    }

    private func finish() {
        guard !exiting else { return }
        exiting = true
        // `exit` plutôt que `terminate` : pas de demande de confirmation, pas d'allers-retours.
        exit(0)
    }

    /// Le relais quitte quand le processus Ferrovisor disparaît (même tué).
    private func watchParent() {
        let source = DispatchSource.makeProcessSource(
            identifier: config.parentPID, eventMask: .exit, queue: .main)
        source.setEventHandler { [weak self] in self?.finish() }
        source.resume()
        parentWatch = source
        if kill(config.parentPID, 0) != 0 && errno == ESRCH { finish() }
    }

    private func connect() {
        do {
            let c = try connectUnix(path: config.socketPath)
            connection = c
            c.startReading(
                onLine: { [weak self] line in
                    guard let command = ProxyWire.decode(ProxyCommand.self, line: line) else { return }
                    DispatchQueue.main.async { MainActor.assumeIsolated { self?.handle(command) } }
                },
                onClose: { [weak self] in
                    DispatchQueue.main.async { MainActor.assumeIsolated { self?.finish() } }
                })
            c.send(ProxyEvent.hello(key: config.key, pid: ProcessInfo.processInfo.processIdentifier))
        } catch {
            // Ferrovisor n'écoute plus (ou pas encore) : on réessaie un peu, puis on quitte.
            if Date().timeIntervalSince(started) > 5 {
                finish()
                return
            }
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) {
                MainActor.assumeIsolated { self.connect() }
            }
        }
    }

    // MARK: Messages de Ferrovisor

    private func handle(_ command: ProxyCommand) {
        switch command {
        case .state(let newName, let list):
            name = newName
            windows = list
            buildMenus()
        case .icon(let path):
            if let image = NSImage(contentsOfFile: path) { NSApp.applicationIconImage = image }
        case .quit:
            finish()
        }
    }

    private func send(_ event: ProxyEvent) {
        connection?.send(event)
    }

    // MARK: Activation

    /// Clic sur l'icône du Dock (ou ⌘Tab) : macOS a activé ce relais. Ferrovisor possède les
    /// fenêtres et le clavier : on lui cède l'activation (coopérative, macOS 14+) et on lui dit
    /// quelle application ramener devant. Pas de retour : Ferrovisor n'active jamais un relais.
    private func requestFront(window: UInt64? = nil) {
        // Au lancement, macOS peut activer un instant le relais : ce n'est pas un clic.
        guard Date().timeIntervalSince(started) > 0.7 else { return }
        guard Date().timeIntervalSince(lastActivate) > 0.25 else { return }
        lastActivate = Date()
        if let parent = NSRunningApplication(processIdentifier: config.parentPID) {
            NSApp.yieldActivation(to: parent)
            _ = parent.activate(from: NSRunningApplication.current, options: [])
        }
        if let window { send(.window(id: window)) } else { send(.activate) }
    }

    func applicationDidBecomeActive(_ notification: Notification) { requestFront() }

    func applicationShouldHandleReopen(_ sender: NSApplication, hasVisibleWindows: Bool) -> Bool {
        requestFront()
        return false
    }

    /// ⌘Q, « Quitter » du Dock : on ne quitte pas, on demande à Ferrovisor de fermer les fenêtres
    /// de l'application Windows (le relais disparaît quand elles sont fermées). Fermeture de
    /// session, redémarrage, extinction : on quitte, sinon macOS interrompt l'opération.
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        if exiting || endsSession() { return .terminateNow }
        send(.quit)
        return .terminateCancel
    }

    private func endsSession() -> Bool {
        let reason = NSAppleEventManager.shared().currentAppleEvent?
            .attributeDescriptor(forKeyword: AEKeyword(kAEQuitReason))?.enumCodeValue
        let ending = [
            kAELogOut, kAEReallyLogOut, kAERestart, kAEShowRestartDialog, kAEShutDown, kAEShowShutdownDialog,
        ]
        return reason.map { r in ending.contains { OSType($0) == r } } ?? false
    }

    // MARK: Menus

    private func title(of w: ProxyWindow) -> String {
        let t = w.title.isEmpty ? tr("Sans titre", "Untitled") : w.title
        return w.minimized ? tr("\(t) (réduite)", "\(t) (minimized)") : t
    }

    private func windowItems() -> [NSMenuItem] {
        windows.map { w in
            let item = ActionItem(title(of: w)) { [weak self] in self?.requestFront(window: w.id) }
            if w.frontmost { item.state = .on }
            return item
        }
    }

    func applicationDockMenu(_ sender: NSApplication) -> NSMenu? {
        let menu = NSMenu()
        for item in windowItems() { menu.addItem(item) }
        if let target = windows.first(where: \.frontmost) ?? windows.first {
            if !menu.items.isEmpty { menu.addItem(.separator()) }
            menu.addItem(ActionItem(tr("Fermer", "Close")) { [weak self] in self?.send(.close(id: target.id)) })
        }
        return menu
    }

    /// Barre des menus quand le relais est (brièvement) actif : nom de l'application, Quitter
    /// (= fermer ses fenêtres Windows) et menu Fenêtre.
    private func buildMenus() {
        let main = NSMenu()
        let appItem = NSMenuItem()
        main.addItem(appItem)
        let appMenu = NSMenu(title: name)
        appMenu.addItem(
            ActionItem(tr("Fermer les fenêtres de \(name)", "Close \(name) windows"), key: "q") { [weak self] in
                self?.send(.quit)
            })
        appItem.submenu = appMenu
        let windowItem = NSMenuItem()
        main.addItem(windowItem)
        let windowMenu = NSMenu(title: tr("Fenêtre", "Window"))
        for item in windowItems() { windowMenu.addItem(item) }
        windowItem.submenu = windowMenu
        NSApp.mainMenu = main
        NSApp.windowsMenu = windowMenu
    }
}

guard let config = ProxyConfig.parse(Array(CommandLine.arguments.dropFirst())) else {
    FileHandle.standardError.write(
        Data("usage : FerrovisorAppProxy --socket <chemin> --key <clé> --parent <pid>\n".utf8))
    exit(2)
}
let application = NSApplication.shared
let delegate = ProxyDelegate(config: config)
application.delegate = delegate
application.setActivationPolicy(.regular)
application.run()
