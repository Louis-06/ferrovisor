import Foundation
import ProxyKit

// Cohérence, phase 6b : une icône du Dock par application Windows. Logique pure : regroupement
// des fenêtres en applications (clé d'application), choix de la fenêtre à ramener devant, état
// envoyé aux relais, et planification de leur vie (quand en lancer ou en arrêter un).

/// Clé d'application : l'AppUserModelID s'il existe (regroupement de la barre des tâches :
/// PWA d'Edge, applications empaquetées), sinon le chemin de l'exécutable en minuscules. Même règle
/// que `fv_agent_proto::app_key` côté agent.
public enum AppKey {
    public static func key(appId: String, exePath: String) -> String? {
        if !appId.isEmpty { return "id:" + appId }
        if !exePath.isEmpty { return "exe:" + exePath.lowercased() }
        return nil
    }

    public static func key(for w: WinInfo) -> String? { key(appId: w.appId, exePath: w.exePath) }
}

/// Une fenêtre d'une application Windows.
public struct AppWindow: Equatable, Sendable {
    public var id: UInt64
    public var title: String
    /// Rang Z (0 = au-dessus de toutes les fenêtres de Windows).
    public var z: Int
    public var minimized: Bool
    /// Boîte de dialogue ou fenêtre possédée par une autre : pas listée dans le menu du Dock.
    public var owned: Bool
    public var foreground: Bool

    public init(
        id: UInt64, title: String, z: Int, minimized: Bool = false, owned: Bool = false,
        foreground: Bool = false
    ) {
        self.id = id
        self.title = title
        self.z = z
        self.minimized = minimized
        self.owned = owned
        self.foreground = foreground
    }
}

/// Fenêtre à ramener devant quand on active l'application.
public struct ActivationTarget: Equatable, Sendable {
    public var id: UInt64
    /// La fenêtre est réduite : il faut la restaurer.
    public var restore: Bool

    public init(id: UInt64, restore: Bool) {
        self.id = id
        self.restore = restore
    }
}

/// Une application Windows et ses fenêtres (de la plus récente à la plus ancienne : ordre Z).
public struct AppGroup: Equatable, Sendable {
    public var key: String
    public var name: String
    public var exePath: String
    public var appId: String
    public var windows: [AppWindow]

    public init(
        key: String, name: String, exePath: String, appId: String, windows: [AppWindow]
    ) {
        self.key = key
        self.name = name
        self.exePath = exePath
        self.appId = appId
        self.windows = windows
    }

    /// Fenêtres du menu du Dock : les fenêtres principales (les boîtes de dialogue seulement s'il
    /// n'y a rien d'autre).
    public var menuWindows: [AppWindow] {
        let main = windows.filter { !$0.owned }
        return main.isEmpty ? windows : main
    }

    /// La fenêtre la plus récente de l'application : celle du dessus, hors réduites ; à défaut,
    /// la réduite la plus récente (à restaurer).
    public func activationTarget() -> ActivationTarget? {
        if let w = windows.first(where: { !$0.minimized }) {
            return ActivationTarget(id: w.id, restore: false)
        }
        if let w = windows.first { return ActivationTarget(id: w.id, restore: true) }
        return nil
    }

    /// Fenêtres à fermer pour quitter l'application : les boîtes de dialogue d'abord, puis les
    /// fenêtres principales.
    public var closeOrder: [UInt64] {
        windows.filter(\.owned).map(\.id) + windows.filter { !$0.owned }.map(\.id)
    }

    /// État envoyé au relais.
    public func proxyCommand() -> ProxyCommand {
        let frontmost = activationTarget()?.id
        let list = menuWindows.map {
            ProxyWindow(id: $0.id, title: $0.title, minimized: $0.minimized, frontmost: $0.id == frontmost)
        }
        return .state(name: name, windows: list)
    }
}

public enum AppGrouping {
    /// Applications présentes dans une liste de fenêtres, la plus récente (fenêtre la plus haute)
    /// d'abord. Seules les fenêtres `normal` et `dialog` ayant une application comptent : bureau,
    /// barre système, menus, info-bulles et panneaux du shell sont ignorés.
    public static func groups(from list: [WinInfo]) -> [AppGroup] {
        var order: [String] = []
        var byKey: [String: [WinInfo]] = [:]
        for w in list.sorted(by: { $0.z < $1.z }) {
            guard w.kind == .normal || w.kind == .dialog, let key = AppKey.key(for: w) else { continue }
            if byKey[key] == nil { order.append(key) }
            byKey[key, default: []].append(w)
        }
        return order.map { key in
            let ws = byKey[key] ?? []
            return AppGroup(
                key: key,
                name: displayName(names: ws.map(\.appName), exePath: ws.first?.exePath ?? ""),
                exePath: ws.first?.exePath ?? "", appId: ws.first?.appId ?? "",
                windows: ws.map {
                    AppWindow(
                        id: $0.id, title: $0.title, z: Int($0.z), minimized: $0.minimized,
                        owned: $0.owner != 0, foreground: $0.foreground)
                })
        }
    }

    /// Nom affiché : le premier nom non vide annoncé par l'agent, sinon le nom du fichier de
    /// l'exécutable (sans extension).
    public static func displayName(names: [String], exePath: String) -> String {
        if let n = names.map({ $0.trimmingCharacters(in: .whitespacesAndNewlines) }).first(where: {
            !$0.isEmpty
        }) {
            return n
        }
        let file = exePath.split(whereSeparator: { $0 == "\\" || $0 == "/" }).last.map(String.init) ?? ""
        let stem = file.contains(".") ? String(file[..<file.lastIndex(of: ".")!]) : file
        return stem.isEmpty ? "Application Windows" : stem
    }
}

/// Décide quand lancer et arrêter les relais du Dock (temps en secondes, injecté : testable).
/// - Un relais se lance quand l'application existe depuis `launchDelay` (une fenêtre qui
///   clignote n'a pas d'icône) et que son icône est arrivée, ou après `iconWait` sans elle.
/// - Il s'arrête quand l'application n'a plus de fenêtre depuis `quitGrace`.
/// - Un relais qui disparaît de lui-même (arrêt forcé par l'utilisateur) n'est pas relancé tant
///   que l'application n'a pas fermé toutes ses fenêtres.
public struct ProxyPlanner: Sendable {
    public enum Action: Equatable, Sendable {
        case launch(String)
        case quit(String)
    }

    public var launchDelay = 0.3
    public var iconWait = 1.5
    public var quitGrace = 1.2
    public var maxProxies = 24

    private var firstSeen: [String: Double] = [:]
    private var lastSeen: [String: Double] = [:]
    public private(set) var running: Set<String> = []
    private var dismissed: Set<String> = []

    public init() {}

    /// `present` : clés des applications ayant des fenêtres (ordre de récence) ; `iconReady` :
    /// celles dont l'icône est connue.
    public mutating func step(now: Double, present: [String], iconReady: Set<String>) -> [Action] {
        var actions: [Action] = []
        let presentSet = Set(present)
        for key in present {
            lastSeen[key] = now
            if firstSeen[key] == nil { firstSeen[key] = now }
        }
        for key in Array(lastSeen.keys) where !presentSet.contains(key) {
            guard let last = lastSeen[key], now - last >= quitGrace else { continue }
            if running.remove(key) != nil { actions.append(.quit(key)) }
            lastSeen[key] = nil
            firstSeen[key] = nil
            dismissed.remove(key)
        }
        for key in present where !running.contains(key) && !dismissed.contains(key) {
            guard running.count < maxProxies, let first = firstSeen[key] else { continue }
            let age = now - first
            if age >= launchDelay && (iconReady.contains(key) || age >= iconWait) {
                running.insert(key)
                actions.append(.launch(key))
            }
        }
        return actions
    }

    /// Le relais de `key` a disparu sans qu'on le lui demande (ou n'a pas pu démarrer).
    public mutating func exited(_ key: String) {
        guard running.remove(key) != nil else { return }
        if lastSeen[key] != nil { dismissed.insert(key) }
    }

    /// Tout est à arrêter (fin de la Cohérence) : clés des relais en cours.
    public mutating func stopAll() -> [String] {
        let keys = running.sorted()
        running = []
        firstSeen = [:]
        lastSeen = [:]
        dismissed = []
        return keys
    }
}
