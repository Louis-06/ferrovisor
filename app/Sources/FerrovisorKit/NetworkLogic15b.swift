import Foundation

/// Textes et règles (purs, testables) de l'étape 15b : redirections de ports, pare-feu par carte,
/// coupure réseau, statistiques en direct.
extension NetworkLogic {
    // MARK: Pare-feu

    /// Modèles proposés (identifiant du cœur, titre, explication).
    public static let firewallTemplates: [(id: String, title: String, detail: String)] = [
        ("allow_all", "Tout autoriser", "Aucun filtrage (défaut)."),
        (
            "internet_only", "Internet seulement",
            "Internet oui ; les autres VM, le réseau local du Mac et le Mac lui-même (hors DHCP, DNS et dossier partagé) bloqués."
        ),
        (
            "local_blocked", "Réseau local bloqué",
            "Internet et le Mac oui ; les autres VM et le réseau local bloqués."
        ),
        ("cut", "Coupé", "Tout est bloqué, dans les deux sens (le câble reste branché)."),
    ]

    public static func templateTitle(_ id: String?) -> String {
        guard let id else { return "Personnalisé" }
        return firewallTemplates.first { $0.id == id }?.title ?? id
    }

    /// Titre du pare-feu d'une carte : modèle ou « Personnalisé (3 règles) ».
    public static func firewallTitle(template: String?, rules: UInt32) -> String {
        if let template, firewallTemplates.contains(where: { $0.id == template }) { return templateTitle(template) }
        return "Personnalisé (\(rules) règle\(rules > 1 ? "s" : ""))"
    }

    public static func directionTitle(_ d: String) -> String { d == "in" ? "Entrant" : "Sortant" }
    public static func actionTitle(_ a: String) -> String { a == "block" ? "Bloquer" : "Autoriser" }
    public static func protoTitle(_ p: String) -> String { p == "any" ? "Tous" : p.uppercased() }

    /// « Sortant · Bloquer · TCP · 10.0.0.0/8 · ports 80,443 ».
    public static func ruleText(_ r: FirewallRuleInfo) -> String {
        var parts = [directionTitle(r.direction), actionTitle(r.action), protoTitle(r.proto)]
        if let n = r.net, !n.isEmpty { parts.append(n) }
        if let p = r.ports, !p.isEmpty { parts.append("ports \(p)") }
        return parts.joined(separator: " · ")
    }

    /// Compteur d'une règle : « 12 bloqués » ou « 3 autorisés ».
    public static func ruleHitsText(_ r: FirewallRuleInfo) -> String {
        if r.hits == 0 { return "—" }
        return "\(r.hits) \(r.action == "block" ? "bloqué" : "autorisé")\(r.hits > 1 ? "s" : "")"
    }

    /// Valide les champs d'une nouvelle règle ; renvoie la raison du refus.
    public static func ruleProblem(proto: String, net: String, ports: String) -> String? {
        let n = net.trimmingCharacters(in: .whitespaces)
        if !n.isEmpty {
            let parts = n.split(separator: "/", omittingEmptySubsequences: false)
            let octets = parts[0].split(separator: ".", omittingEmptySubsequences: false)
            let okIp = octets.count == 4 && octets.allSatisfy { Int($0).map { (0...255).contains($0) } ?? false }
            let okPrefix = parts.count == 1 || (parts.count == 2 && Int(parts[1]).map { (0...32).contains($0) } ?? false)
            if !okIp || !okPrefix || parts.count > 2 { return "Réseau invalide : « 10.0.0.0/8 » ou une adresse attendu." }
        }
        let p = ports.trimmingCharacters(in: .whitespaces)
        if !p.isEmpty {
            if proto == "icmp" { return "Les ports n'ont pas de sens pour ICMP." }
            for chunk in p.split(separator: ",", omittingEmptySubsequences: false) {
                let r = chunk.trimmingCharacters(in: .whitespaces).split(separator: "-", omittingEmptySubsequences: false)
                let nums = r.compactMap { Int($0.trimmingCharacters(in: .whitespaces)) }
                if r.isEmpty || r.count > 2 || nums.count != r.count || nums.contains(where: { !(1...65535).contains($0) })
                    || (nums.count == 2 && nums[1] < nums[0])
                {
                    return "Ports invalides : « 80 », « 80,443 » ou « 1000-2000 » attendu."
                }
            }
        }
        return nil
    }

    // MARK: Coupure réseau

    public static func linkText(down: Bool) -> String { down ? "Câble débranché" : "Câble branché" }
    public static func cutButtonTitle(down: Bool) -> String { down ? "Rebrancher le câble" : "Couper le câble" }
    public static let cutHelp =
        "Débranche le câble virtuel : Windows voit « câble réseau débranché ». Fonctionne VM en marche et reste en place au redémarrage."

    // MARK: Redirections de ports

    public static let exposeWarning =
        "Écouter sur 0.0.0.0 rend ce port joignable depuis tout le réseau local du Mac (Wi-Fi, Ethernet), pas seulement depuis ce Mac. À éviter sauf besoin précis."

    public static let legacyForwardsNotice =
        "Les redirections de ports ne concernent pas les VM en réseau historique (« user ») : passez la VM sur un réseau Ferrovisor."

    /// Seuls les réseaux Partagé et Interne acceptent des redirections.
    public static func supportsForwards(_ kind: NetworkKind) -> Bool { kind == .shared || kind == .internal }

    /// « 127.0.0.1:8080 → web:80 (TCP) ».
    public static func forwardTitle(_ f: PortForwardInfo) -> String {
        "\(f.listen):\(f.port) → \(f.target):\(f.targetPort) (\(f.proto.uppercased()))"
    }

    public enum ForwardHealth: Equatable { case active, waiting, off, problem }

    /// État résumé d'une redirection pour la pastille de couleur.
    public static func forwardHealth(_ f: PortForwardInfo) -> ForwardHealth {
        if f.active { return f.targetIp == nil ? .waiting : .active }
        if f.message.contains("déjà utilisé") || f.message.contains("impossible") || f.message.contains("privilèges") {
            return .problem
        }
        return .off
    }

    public static func forwardUsage(_ f: PortForwardInfo) -> String {
        if f.accepted == 0 && f.activeConns == 0 { return "aucune connexion" }
        return "\(f.accepted) connexion\(f.accepted > 1 ? "s" : "") · \(f.activeConns) en cours · "
            + "vers la VM \(bytesText(f.bytesIn)) · depuis la VM \(bytesText(f.bytesOut))"
    }

    /// Valide le formulaire d'ajout ; renvoie la raison du refus.
    public static func forwardProblem(
        port: String, target: String, targetPort: String, existing: [PortForwardInfo], proto: String
    ) -> String? {
        guard let p = UInt16(port.trimmingCharacters(in: .whitespaces)), p > 0 else {
            return "Port du Mac : un nombre de 1 à 65535."
        }
        if target.trimmingCharacters(in: .whitespaces).isEmpty { return "Choisissez la VM (ou une adresse IPv4)." }
        guard let tp = UInt16(targetPort.trimmingCharacters(in: .whitespaces)), tp > 0 else {
            return "Port de la VM : un nombre de 1 à 65535."
        }
        if existing.contains(where: { $0.port == p && $0.proto == proto }) {
            return "Le port \(p) (\(proto.uppercased())) du Mac est déjà redirigé."
        }
        return nil
    }

    // MARK: Statistiques

    /// « 12,3 Mbit/s », « 850 kbit/s », « 0 bit/s ».
    public static func rateText(_ bps: UInt64) -> String {
        let v = Double(bps)
        func f(_ x: Double, _ unit: String) -> String {
            String(format: x >= 100 ? "%.0f" : "%.1f", x).replacingOccurrences(of: ".", with: ",") + " " + unit
        }
        if v >= 1e9 { return f(v / 1e9, "Gbit/s") }
        if v >= 1e6 { return f(v / 1e6, "Mbit/s") }
        if v >= 1e3 { return f(v / 1e3, "kbit/s") }
        return "\(bps) bit/s"
    }

    /// Valeurs de la courbe ramenées à 0…1 (le plus haut débit de la fenêtre = 1) ; une fenêtre
    /// de moins de `count` points est complétée à gauche par des zéros.
    public static func sparkline(_ values: [UInt64], count: Int = 60) -> [Double] {
        let tail = Array(values.suffix(count))
        let padded = Array(repeating: UInt64(0), count: max(0, count - tail.count)) + tail
        let top = max(padded.max() ?? 0, 1)
        return padded.map { Double($0) / Double(top) }
    }

    /// Pertes : « 0 » ou « 3 (pare-feu 2, câble 1) ».
    public static func dropsText(_ s: NicStats) -> String {
        let total = s.dropsQueue + s.dropsLink + s.dropsFirewall
        if total == 0 { return "0" }
        var parts: [String] = []
        if s.dropsFirewall > 0 { parts.append("pare-feu \(s.dropsFirewall)") }
        if s.dropsLink > 0 { parts.append("câble \(s.dropsLink)") }
        if s.dropsQueue > 0 { parts.append("file pleine \(s.dropsQueue)") }
        return "\(total) (\(parts.joined(separator: ", ")))"
    }

    /// « TCP 93.184.216.34:443 · ↑ 12 Kio ↓ 1,2 Mio ».
    public static func flowText(_ f: NicFlow) -> String {
        "\(f.tcp ? "TCP" : "UDP") \(f.dst):\(f.dstPort) · ↑ \(bytesText(f.outBytes)) ↓ \(bytesText(f.inBytes))"
    }

    /// Statistiques de la carte `index` dans la liste renvoyée par le cœur.
    public static func stats(for index: UInt32, in all: [NicStats]) -> NicStats? {
        all.first { $0.nic == index }
    }
}
