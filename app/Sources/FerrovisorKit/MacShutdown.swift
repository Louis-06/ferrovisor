import Foundation

/// Extinction ou redémarrage du Mac : les VM ne survivent pas, contrairement à une fermeture de
/// session. Sans arrêt propre, leur système verrait une coupure de courant.
public enum MacShutdown {
    /// Attribut `kAEQuitReason` de la demande de quitter, posé par macOS.
    static let reasonKey = fourCC("why?")
    /// `kAEShutDown`, `kAEShowShutdownDialog`, `kAERestart`, `kAEShowRestartDialog`.
    static let reasons = Set(["shut", "rsdn", "rest", "rrst"].map(fourCC))

    static func fourCC(_ s: String) -> UInt32 { s.utf8.reduce(0) { $0 << 8 | UInt32($1) } }

    /// La demande de quitter `event` vient-elle d'une extinction ou d'un redémarrage du Mac ?
    /// (`nil`, ⌘Q ou simple fermeture de session : non.)
    public static func requested(by event: NSAppleEventDescriptor?) -> Bool {
        guard let event else { return false }
        let reason = event.attributeDescriptor(forKeyword: reasonKey) ?? event.paramDescriptor(forKeyword: reasonKey)
        guard let reason else { return false }
        return reasons.contains(reason.enumCodeValue) || reasons.contains(reason.typeCodeValue)
    }

    public struct Machine: Equatable, Sendable {
        public let name: String
        public let paused: Bool

        public init(name: String, paused: Bool) {
            self.name = name
            self.paused = paused
        }
    }

    /// Les VM à éteindre : tout ce qui n'est pas arrêté.
    public static func toStop(_ vms: [VmInfo]) -> [Machine] {
        vms.filter { vm in
            switch vm.state {
            case .stopped, .error: false
            case .starting, .running, .stopping: true
            }
        }.map { Machine(name: $0.name, paused: $0.paused) }
    }

    /// Éteint toutes les machines en même temps, macOS n'attendant pas indéfiniment ; une machine en
    /// pause reprend d'abord, sinon son système n'entendrait pas la demande. Renvoie les échecs, dans
    /// l'ordre de `machines`.
    public static func stopAll(
        _ machines: [Machine],
        resume: @escaping @Sendable (String) async throws -> Void,
        stop: @escaping @Sendable (String) async throws -> Void
    ) async -> [(name: String, error: any Error)] {
        await withTaskGroup(of: (Int, (any Error)?).self) { group in
            for (i, m) in machines.enumerated() {
                group.addTask {
                    do {
                        if m.paused { try await resume(m.name) }
                        try await stop(m.name)
                        return (i, nil)
                    } catch {
                        return (i, error)
                    }
                }
            }
            var failed: [(Int, any Error)] = []
            for await (i, error) in group { if let error { failed.append((i, error)) } }
            return failed.sorted { $0.0 < $1.0 }.map { (machines[$0.0].name, $0.1) }
        }
    }
}
