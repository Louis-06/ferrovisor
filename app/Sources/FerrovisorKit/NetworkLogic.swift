import Foundation

/// Textes et règles (purs, testables) de la section « Réseau » d'une VM et de la fenêtre « Réseaux ».
public enum NetworkLogic {
    /// Nom du réseau par défaut des nouvelles VM : toujours présent, jamais supprimable.
    public static let defaultNetwork = "partage"

    public static func kindTitle(_ kind: NetworkKind) -> String {
        switch kind {
        case .shared: return "Partagé (NAT)"
        case .internal: return "Interne"
        case .isolated: return "Isolé"
        case .bridge: return "Pont"
        case .hostOnly: return "Hôte seul"
        }
    }

    public static func kindExplanation(_ kind: NetworkKind) -> String {
        switch kind {
        case .shared: return "Internet par le Mac (NAT), DHCP et DNS ; les VM se voient entre elles."
        case .internal: return "Les VM se voient entre elles, sans Internet ; DHCP et DNS."
        case .isolated: return "Les VM se voient entre elles seulement ; DHCP au choix, pas de DNS vers l'extérieur."
        case .bridge:
            return "Les VM sont sur le réseau réel d'une interface du Mac (Wi-Fi, Ethernet, Ethernet USB) et en reçoivent leur adresse. Pas de DHCP ni de NAT de Ferrovisor ; pare-feu, qualité du lien, statistiques et capture s'appliquent. Exige l'assistant réseau."
        case .hostOnly:
            return "Une vraie interface côté Mac : le Mac joint les VM directement, sans Internet. DHCP de vmnet. Exige l'assistant réseau."
        }
    }

    /// Ligne de la liste des réseaux : « Partagé (NAT) · 10.0.2.0/24 · DHCP ».
    public static func summary(_ n: NetworkSummary) -> String {
        switch n.kind {
        case .bridge: return "\(kindTitle(n.kind)) · sur \(n.interface ?? "?")"
        case .hostOnly:
            return "\(kindTitle(n.kind)) · \(n.subnet.isEmpty ? "sous-réseau choisi par vmnet" : n.subnet) · DHCP de vmnet"
        default: return "\(kindTitle(n.kind)) · \(n.subnet) · \(n.dhcp ? "DHCP" : "sans DHCP")"
        }
    }

    /// Raison pour laquelle le réseau ne peut pas être supprimé ; `nil` : possible.
    public static func deleteBlock(_ n: NetworkSummary, usedBy vms: [String]) -> String? {
        if n.name == defaultNetwork { return "Le réseau « \(defaultNetwork) » est le réseau par défaut : il ne se supprime pas." }
        if !vms.isEmpty { return "Utilisé par : \(vms.joined(separator: ", "))." }
        return nil
    }

    /// Validation du nom d'un nouveau réseau (étiquette DNS : lettres, chiffres, tirets) ; renvoie
    /// la raison du refus, `nil` si le nom convient.
    public static func nameProblem(_ name: String, existing: [String]) -> String? {
        let n = name.trimmingCharacters(in: .whitespaces)
        if n.isEmpty { return "Donnez un nom au réseau." }
        if n.count > 32 { return "Nom trop long (32 caractères au plus)." }
        let ok = n.unicodeScalars.allSatisfy { ($0.isASCII && ($0.properties.isAlphabetic || ("0"..."9").contains(Character($0)))) || $0 == "-" || $0 == "_" }
        if !ok { return "Lettres sans accent, chiffres, « - » et « _ » seulement." }
        if existing.contains(where: { $0.lowercased() == n.lowercased() }) { return "Ce nom existe déjà." }
        return nil
    }

    /// Nom proposé pour un nouveau réseau : « reseau », « reseau-2 », …
    public static func suggestName(existing: [String]) -> String {
        let used = Set(existing.map { $0.lowercased() })
        if !used.contains("reseau") { return "reseau" }
        var i = 2
        while used.contains("reseau-\(i)") { i += 1 }
        return "reseau-\(i)"
    }

    /// Réseaux proposés dans le menu d'une carte : tous ; le réseau actuel en premier s'il a disparu
    /// (VM configurée sur un réseau supprimé à la main), pour que le menu reste cohérent.
    public static func menuChoices(networks: [NetworkSummary], current: String) -> [String] {
        var names = networks.map(\.name)
        if !names.contains(current) { names.insert(current, at: 0) }
        return names
    }

    /// Texte d'une carte : « Carte 1 · partage · 10.0.2.101 ».
    public static func nicText(_ nic: VmNic) -> String {
        "Carte \(nic.index + 1) · \(nic.network) · \(nic.ip ?? "adresse inconnue")"
    }

    /// Les cartes se modifient VM arrêtée seulement.
    public static func nicEditBlock(running: Bool, stopped: Bool) -> String? {
        stopped && !running ? nil : "Arrêtez la VM pour modifier ses cartes réseau."
    }

    /// On garde au moins une carte ? Non : une VM peut ne plus avoir de réseau du tout.
    public static func canAddNic(count: Int) -> Bool { count < 4 }

    /// Fin d'un bail : « dans 23 h 59 min », « expiré ».
    public static func expiryText(expires: UInt64, now: UInt64) -> String {
        if expires <= now { return "expiré" }
        let minutes = Int((expires - now) / 60)
        if minutes < 1 { return "dans moins d'une minute" }
        if minutes < 60 { return "dans \(minutes) min" }
        return "dans \(minutes / 60) h \(minutes % 60) min"
    }

    /// Octets reçus ou émis : « 1,5 Gio ».
    public static func bytesText(_ bytes: UInt64) -> String {
        let kib = Double(bytes) / 1024
        if kib < 1 { return "\(bytes) o" }
        if kib < 1024 { return "\(Int(kib.rounded())) Kio" }
        let mib = kib / 1024
        if mib < 1024 { return "\(Int(mib.rounded())) Mio" }
        return String(format: "%.1f Gio", mib / 1024).replacingOccurrences(of: ".", with: ",")
    }

    /// Message d'avertissement d'une VM encore en `mode: user` historique.
    public static let legacyNotice =
        "Cette VM utilise le réseau historique (« user ») : rien n'a changé pour elle. Ajoutez une carte pour la passer sur les réseaux Ferrovisor (son adresse IP changera)."
}

// MARK: Adresse IP et rafraîchissement des cartes

extension NetworkLogic {
    /// Adresse affichée d'une carte : l'adresse du bail, « en attente d'adresse… » tant que la VM
    /// tourne sans bail, « — » VM arrêtée.
    public static func ipText(ip: String?, vmActive: Bool) -> String {
        if let ip, !ip.isEmpty { return ip }
        return vmActive ? "en attente d'adresse…" : "—"
    }

    /// Faut-il relire les cartes à ce tick (1 par seconde) ? Chaque seconde tant qu'une carte n'a pas
    /// d'adresse (le bail arrive quelques secondes après le démarrage), toutes les 5 s sinon.
    public static func shouldReloadNics(tick: Int, nics: [VmNic], vmActive: Bool) -> Bool {
        guard vmActive else { return false }
        if nics.contains(where: { $0.ip == nil || $0.ip!.isEmpty }) { return true }
        return tick % 5 == 0
    }

    /// Texte d'une ligne de bail : la VM propriétaire, sinon le nom annoncé, sinon « — ».
    public static func leaseOwner(vm: String?, hostname: String?) -> String { vm ?? hostname ?? "—" }
}
