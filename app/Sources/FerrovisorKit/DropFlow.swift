import Foundation

/// Issue d'un glisser-déposer Mac → Windows, telle que comprise par l'interface.
public enum DropOutcome: Equatable, Sendable {
    /// Déposé à l'endroit voulu.
    case dropped
    /// La cible a refusé : les fichiers ont été copiés sur le Bureau de Windows.
    case fallback(String)
    /// Rien n'a été déposé.
    case failed(String)

    /// Interprète `DropResult` de l'agent : `ok && effect == 0` est le repli sur le Bureau.
    public static func from(ok: Bool, effect: UInt32, message: String) -> DropOutcome {
        if !ok { return .failed(message.isEmpty ? "dépôt refusé par Windows" : message) }
        return effect == 0 ? .fallback(message) : .dropped
    }

    /// Texte bref pour la barre d'état de la fenêtre ; `nil` : rien à signaler.
    public var notice: String? {
        switch self {
        case .dropped: return nil
        case .fallback: return "Dépôt refusé par la cible : fichiers copiés sur le Bureau de Windows"
        case .failed(let why): return "Dépôt impossible : \(why)"
        }
    }
}

public enum DropFlow {
    /// Texte de la barre d'état pendant la copie.
    public static let copyingNotice = "Copie vers Windows…"

    /// Chaîne passée au cœur Rust pour un élément déposé : URL `file://` du chemin réel (les URL
    /// « de référence » du Finder sont résolues), pourcentage-encodée.
    public static func rustURL(_ url: URL) -> String {
        let resolved = (url as NSURL).filePathURL ?? url
        return resolved.standardizedFileURL.absoluteString
    }

    /// Refus à afficher quand le dépôt n'est pas possible (`nil` : possible). `reason` vient du
    /// cœur (transfert indisponible, agent absent) ; sans lecteur d'agent la raison est générique.
    public static func refusal(agentConnected: Bool, reason: String?) -> String? {
        if !agentConnected { return "l'agent Windows n'est pas connecté" }
        return reason
    }
}
