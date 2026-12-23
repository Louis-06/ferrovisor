import Foundation

/// Issue d'un glisser-déposer du Mac vers la VM, telle que comprise par l'interface.
public enum DropOutcome: Equatable, Sendable {
    /// Déposé à l'endroit voulu.
    case dropped
    /// Copié dans un dossier fixe de l'invité (Linux) : le message dit lequel.
    case arrived(String)
    /// La cible a refusé : les fichiers ont été copiés sur le Bureau de Windows.
    case fallback(String)
    /// Rien n'a été déposé.
    case failed(String)

    /// Interprète `DropResult` de l'agent : `ok && effect == 0` est le repli sur le Bureau
    /// de Windows ; sous Linux, l'agent dit où les fichiers sont arrivés.
    public static func from(ok: Bool, effect: UInt32, message: String, linux: Bool = false) -> DropOutcome {
        let guest = linux ? "Linux" : "Windows"
        if !ok { return .failed(message.isEmpty ? String(localized: "dépôt refusé par \(guest)") : message) }
        if linux { return .arrived(message) }
        return effect == 0 ? .fallback(message) : .dropped
    }

    /// Texte bref pour la barre d'état de la fenêtre ; `nil` : rien à signaler.
    public var notice: String? {
        switch self {
        case .dropped: return nil
        case .arrived(let message): return message
        case .fallback: return String(localized: "Dépôt refusé par la cible : fichiers copiés sur le Bureau de Windows")
        case .failed(let why): return String(localized: "Dépôt impossible : \(why)")
        }
    }
}

public enum DropFlow {
    /// Texte de la barre d'état pendant la copie.
    public static func copyingNotice(linux: Bool) -> String {
        linux ? String(localized: "Copie vers Linux…") : String(localized: "Copie vers Windows…")
    }

    /// Chaîne passée au cœur Rust pour un élément déposé : URL `file://` du chemin réel (les URL
    /// « de référence » du Finder sont résolues), pourcentage-encodée.
    public static func rustURL(_ url: URL) -> String {
        let resolved = (url as NSURL).filePathURL ?? url
        return resolved.standardizedFileURL.absoluteString
    }

    /// Refus à afficher quand le dépôt n'est pas possible (`nil` : possible). `reason` vient du
    /// cœur (transfert indisponible, agent absent) ; sans lecteur d'agent la raison est générique.
    public static func refusal(agentConnected: Bool, reason: String?) -> String? {
        if !agentConnected { return String(localized: "l'agent de la VM n'est pas connecté") }
        return reason
    }
}
