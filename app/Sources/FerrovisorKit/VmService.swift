import Foundation

/// Accès au cœur Rust. Les appels bloquants s'exécutent hors du thread principal.
public final class VmService: Sendable {
    private let manager = FvManager()

    public init() {}

    public func list() async throws -> [VmInfo] {
        try await Task.detached { [manager] in try manager.listVms() }.value
    }

    public func create(_ request: CreateVmRequest) async throws -> VmInfo {
        try await Task.detached { [manager] in try manager.createVm(req: request) }.value
    }

    /// Bloquant côté Rust (jusqu'à ~12 s avec l'appui automatique).
    public func start(_ name: String) async throws {
        try await Task.detached { [manager] in try manager.startVm(name: name) }.value
    }

    public func stop(_ name: String, force: Bool) async throws {
        try await Task.detached { [manager] in try manager.stopVm(name: name, force: force) }.value
    }

    public func eject(_ name: String) async throws {
        try await Task.detached { [manager] in try manager.ejectIso(name: name) }.value
    }

    /// Attache le média « Outils Ferrovisor » (à chaud si la VM tourne). Bloquant côté Rust : le
    /// premier appel télécharge ~880 Mo de pilotes virtio-win.
    public func attachTools(_ name: String) async throws {
        try await Task.detached { [manager] in try manager.attachTools(name: name) }.value
    }

    public func detachTools(_ name: String) async throws {
        try await Task.detached { [manager] in try manager.detachTools(name: name) }.value
    }

    /// Change le mode clavier de la VM (persisté).
    public func setKeyboardMode(_ name: String, _ mode: KeyboardMode) async throws {
        try await Task.detached { [manager] in
            try manager.setKeyboardMode(name: name, mode: mode)
        }.value
    }

    /// Active ou coupe le partage du presse-papiers (persisté).
    public func setClipboardSharing(_ name: String, _ enabled: Bool) async throws {
        try await Task.detached { [manager] in
            try manager.setClipboardSharing(name: name, enabled: enabled)
        }.value
    }

    /// Partage un dossier du Mac avec l'invité (persisté).
    public func setShare(_ name: String, path: String, readOnly: Bool) async throws -> ShareChange {
        try await Task.detached { [manager] in
            try manager.setShare(name: name, path: path, readOnly: readOnly)
        }.value
    }

    /// Retire le dossier partagé (persisté).
    public func clearShare(_ name: String) async throws -> ShareChange {
        try await Task.detached { [manager] in try manager.clearShare(name: name) }.value
    }

    /// Samba (Homebrew) est-il installé ?
    public func sambaInstalled() -> Bool { manager.sambaInstalled() }

    /// Règle le suivi de la taille de la fenêtre Écran (persisté).
    public func setDisplayResize(_ name: String, _ mode: DisplayResize) async throws {
        try await Task.detached { [manager] in
            try manager.setDisplayResize(name: name, mode: mode)
        }.value
    }

    /// Active ou coupe la haute résolution Retina (persisté).
    public func setDisplayRetina(_ name: String, _ retina: Bool) async throws {
        try await Task.detached { [manager] in
            try manager.setDisplayRetina(name: name, retina: retina)
        }.value
    }

    public func delete(_ name: String) async throws {
        try await Task.detached { [manager] in try manager.deleteVm(name: name) }.value
    }

    public func doctor() async -> [ToolCheck] {
        await Task.detached { [manager] in manager.doctor() }.value
    }

    public func hostLimits() -> HostLimits { manager.hostLimits() }

    public func bundleURL(for name: String) -> URL {
        URL(fileURLWithPath: manager.vmsRootPath(), isDirectory: true)
            .appendingPathComponent("\(name).fvm", isDirectory: true)
    }
}

/// Message d'erreur lisible (en français) pour l'interface.
public func message(for error: Error) -> String {
    if let e = error as? FvError {
        switch e {
        case .InvalidConfig(let message), .Backend(let message), .Io(let message):
            return message
        case .NotFound(let name):
            return "VM « \(name) » introuvable."
        case .AlreadyExists(let name):
            return name.isEmpty ? "Une VM de ce nom existe déjà." : "Une VM nommée « \(name) » existe déjà."
        case .AlreadyRunning:
            return "La VM est déjà en cours d'exécution."
        case .NotRunning:
            return "La VM n'est pas en cours d'exécution."
        }
    }
    return error.localizedDescription
}
