import Foundation

// Dialogue entre Ferrovisor et ses relais du Dock (phase 6b) : des lignes JSON sur une socket
// Unix (`run/` du dossier de support). L'app écoute ; chaque relais s'y connecte au démarrage,
// se présente (`hello`) puis reçoit l'état de son application. Pas de port réseau ; la socket
// est réservée à l'utilisateur (0600, dossier 0700).

/// Une fenêtre de l'application Windows, telle que le relais l'affiche dans son menu.
public struct ProxyWindow: Codable, Equatable, Sendable {
    public var id: UInt64
    public var title: String
    public var minimized: Bool
    /// La fenêtre que l'icône du Dock ramènerait devant.
    public var frontmost: Bool

    public init(id: UInt64, title: String, minimized: Bool, frontmost: Bool) {
        self.id = id
        self.title = title
        self.minimized = minimized
        self.frontmost = frontmost
    }
}

/// Relais → app.
public enum ProxyEvent: Codable, Equatable, Sendable {
    /// Présentation : la clé d'application du relais et son pid.
    case hello(key: String, pid: Int32)
    /// Clic sur l'icône du Dock, réouverture : amener l'application devant.
    case activate
    /// Entrée du menu du Dock : amener cette fenêtre devant.
    case window(id: UInt64)
    /// « Fermer » du menu du Dock.
    case close(id: UInt64)
    /// ⌘Q ou « Quitter » du Dock : fermer les fenêtres de l'application Windows.
    case quit
}

/// App → relais.
public enum ProxyCommand: Codable, Equatable, Sendable {
    /// Nom de l'application et fenêtres ouvertes (de la plus récente à la plus ancienne).
    case state(name: String, windows: [ProxyWindow])
    /// Icône du Dock à poser maintenant (fichier PNG).
    case icon(path: String)
    /// Le relais doit quitter (fin de la Cohérence, application fermée).
    case quit
}

/// Codage en lignes JSON (une ligne par message, terminée par `\n`).
public enum ProxyWire {
    public static func encode<T: Encodable>(_ message: T) -> Data? {
        guard var data = try? JSONEncoder().encode(message) else { return nil }
        data.append(0x0A)
        return data
    }

    public static func decode<T: Decodable>(_ type: T.Type, line: Data) -> T? {
        try? JSONDecoder().decode(type, from: line)
    }
}

/// Découpe un flux d'octets en lignes ; une ligne trop longue est abandonnée.
public struct LineBuffer: Sendable {
    public static let maxLine = 1 << 20
    private var buffer = Data()
    private var overflow = false

    public init() {}

    /// Ajoute des octets et rend les lignes complètes (sans le `\n`, non vides).
    public mutating func append(_ data: Data) -> [Data] {
        var lines: [Data] = []
        for byte in data {
            if byte == 0x0A {
                if !overflow && !buffer.isEmpty { lines.append(buffer) }
                buffer.removeAll(keepingCapacity: true)
                overflow = false
            } else if !overflow {
                buffer.append(byte)
                if buffer.count > Self.maxLine {
                    buffer.removeAll()
                    overflow = true
                }
            }
        }
        return lines
    }
}

/// Arguments de lancement d'un relais.
public struct ProxyConfig: Equatable, Sendable {
    public var socketPath: String
    public var key: String
    /// Pid de l'app Ferrovisor : le relais quitte quand il disparaît.
    public var parentPID: Int32

    public init(socketPath: String, key: String, parentPID: Int32) {
        self.socketPath = socketPath
        self.key = key
        self.parentPID = parentPID
    }

    public var arguments: [String] {
        ["--socket", socketPath, "--key", key, "--parent", String(parentPID)]
    }

    /// Relit `arguments` (sans le nom du programme) ; `nil` si incomplets.
    public static func parse(_ args: [String]) -> ProxyConfig? {
        var socket: String?
        var key: String?
        var parent: Int32?
        var i = 0
        while i + 1 < args.count {
            switch args[i] {
            case "--socket": socket = args[i + 1]
            case "--key": key = args[i + 1]
            case "--parent": parent = Int32(args[i + 1])
            default: i += 1; continue
            }
            i += 2
        }
        guard let socket, let key, let parent, parent > 0, !socket.isEmpty, !key.isEmpty
        else { return nil }
        return ProxyConfig(socketPath: socket, key: key, parentPID: parent)
    }
}

/// Emplacements des fichiers de la Cohérence dans le dossier de support de Ferrovisor.
public enum ProxyPaths {
    /// Longueur maximale d'un chemin de socket Unix (`sun_path`, octets, zéro final compris).
    public static let maxSocketPath = 104

    public static func supportDirectory(home: URL = FileManager.default.homeDirectoryForCurrentUser)
        -> URL
    {
        home.appendingPathComponent("Library/Application Support/Ferrovisor", isDirectory: true)
    }

    /// Socket d'écoute de l'app de pid `pid` : `<support>/run/coherence-<pid>.sock`, ou à défaut
    /// (chemin trop long pour une socket Unix) dans le dossier temporaire.
    public static func socketPath(support: URL, pid: Int32, temporary: URL = FileManager.default.temporaryDirectory)
        -> String
    {
        let preferred = support.appendingPathComponent("run/coherence-\(pid).sock").path
        if preferred.utf8.count < maxSocketPath { return preferred }
        return temporary.appendingPathComponent("fv-\(pid).sock").path
    }

    /// Dossier des relais d'une VM : `<support>/AppProxies/<vm>`.
    public static func proxiesDirectory(support: URL, vm: String) -> URL {
        support.appendingPathComponent("AppProxies", isDirectory: true)
            .appendingPathComponent(slug(vm), isDirectory: true)
    }

    /// Nom de VM utilisable comme nom de dossier et dans un identifiant de bundle.
    public static func slug(_ text: String) -> String {
        let allowed = Set("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-")
        var out = String(text.map { allowed.contains($0) ? $0 : "-" })
        if out.isEmpty || out.allSatisfy({ $0 == "-" }) { out = "vm" }
        return out
    }
}
