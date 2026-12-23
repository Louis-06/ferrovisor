import Foundation

/// Arrêt inattendu d'une VM (plantage du moteur : `fv-vmm` mort sans arrêt demandé ni
/// extinction par Windows). La détection est dans le cœur Rust (`fv_backend::crash`, exposée par
/// `VmInfo.unexpectedStopDetail`/`unexpectedStopLog`) ; l'app affiche seulement le message.
public enum UnexpectedStop {
    public static let title = String(localized: "La machine virtuelle s'est arrêtée de façon inattendue")

    /// Ce que la fiche affiche.
    public struct Notice: Equatable, Sendable {
        public let title: String
        /// Dernière ligne d'erreur du journal.
        public let detail: String
        /// Journal du moteur (à ouvrir dans le Finder ou Console).
        public let log: URL
    }

    /// Le message à montrer, ou `nil` : la VM tourne (ou démarre), ou le cœur n'a signalé aucun
    /// plantage (arrêt demandé, extinction normale de Windows).
    public static func notice(state: VmState, detail: String?, log: String?) -> Notice? {
        guard state == .stopped, let detail, !detail.isEmpty, let log, !log.isEmpty else { return nil }
        return Notice(title: title, detail: detail, log: URL(fileURLWithPath: log))
    }

    public static func notice(for vm: VmInfo) -> Notice? {
        notice(state: vm.state, detail: vm.unexpectedStopDetail, log: vm.unexpectedStopLog)
    }
}
