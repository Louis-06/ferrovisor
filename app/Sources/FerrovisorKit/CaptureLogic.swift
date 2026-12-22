import Foundation

/// Logique pure (testable) de la fenêtre « Capture » : couleurs par protocole, fusion des pages
/// lues en direct, arbre de détails, vidage hexadécimal, flux TCP, textes d'état.
public enum CaptureLogic {
    /// Nombre maximal de lignes gardées côté interface (les plus anciennes sortent) : la liste reste
    /// fluide même avec des dizaines de milliers de paquets, le tampon complet reste dans le démon.
    public static let displayLimit = 50_000
    /// Lignes demandées par lecture (une fois par 250 ms en direct).
    public static let pageSize: UInt32 = 1_000

    // MARK: Couleurs par protocole

    /// Famille de couleur d'une ligne ; la vue en tire une teinte discrète.
    public enum Tone: Equatable, Sendable {
        case plain, dns, web, secure, local, icmp, windows, blocked, cable, lost
    }

    public static func tone(_ row: CaptureRow) -> Tone {
        switch row.verdict {
        case "firewall": return .blocked
        case "cable": return .cable
        case "loss": return .lost
        default: break
        }
        switch row.proto {
        case "DNS": return .dns
        case "HTTP": return .web
        case "TLS", "QUIC": return .secure
        case "ARP", "DHCP": return .local
        case "ICMP", "ICMPv6": return .icmp
        case "SMB", "SMB2": return .windows
        default: return .plain
        }
    }

    // MARK: Textes

    /// Heure relative au premier paquet affiché : « 0,001234 » (secondes), comme Wireshark.
    public static func relativeTime(_ ts: UInt64, origin: UInt64) -> String {
        let d = ts >= origin ? ts - origin : 0
        let s = d / 1_000_000_000
        let micro = (d % 1_000_000_000) / 1000
        return "\(s),\(String(format: "%06d", micro))"
    }

    public static func directionText(_ row: CaptureRow) -> String {
        switch row.dir {
        case "out": return "VM →"
        case "in": return "→ VM"
        case "network": return "réseau réel"
        default: return "passerelle"
        }
    }

    /// Mention des paquets coupés (nil : paquet normal).
    public static func verdictText(_ row: CaptureRow) -> String? {
        switch row.verdict {
        case "firewall": return "bloqué"
        case "cable": return "câble débranché"
        case "loss": return "perte simulée"
        default: return nil
        }
    }

    public static func verdictExplanation(_ row: CaptureRow) -> String? {
        switch row.verdict {
        case "firewall": return "Ce paquet a été bloqué par le pare-feu de la carte : il n'a pas atteint sa destination."
        case "cable": return "Ce paquet a été perdu parce que le câble virtuel de la carte est débranché."
        case "loss": return "Ce paquet a été perdu volontairement par le lien dégradé de la carte (perte simulée, réglage « Qualité du lien »)."
        default: return nil
        }
    }

    /// Ligne d'état sous la barre : « En cours · 1 234 vus · 1 200 retenus · 12 bloqués ».
    public static func statusText(_ s: CaptureStatus) -> String {
        var parts = [s.running ? "En cours" : "Arrêtée"]
        parts.append("\(grouped(s.seen)) vus")
        if s.matched != s.seen { parts.append("\(grouped(s.matched)) retenus") }
        if s.blocked > 0 { parts.append("\(grouped(s.blocked)) bloqués ou perdus") }
        if s.overwritten > 0 { parts.append("\(grouped(s.overwritten)) plus anciens écartés (tampon plein)") }
        if let f = s.file {
            parts.append("fichier : \((f as NSString).lastPathComponent) (\(grouped(s.filePackets)) paquets)")
        }
        if s.fileDropped > 0 { parts.append("\(grouped(s.fileDropped)) paquets non écrits (disque trop lent)") }
        if let e = s.fileError { parts.append("erreur fichier : \(e)") }
        return parts.joined(separator: " · ")
    }

    /// 1234567 → « 1 234 567 » (espace insécable fine).
    public static func grouped(_ n: UInt64) -> String {
        let digits = Array(String(n))
        var out = ""
        for (i, c) in digits.enumerated() {
            if i > 0 && (digits.count - i) % 3 == 0 { out.append("\u{202F}") }
            out.append(c)
        }
        return out
    }

    /// Le bouton « Suivre le flux TCP » s'applique aux paquets TCP et aux protocoles portés par TCP.
    public static func isTcpFlow(_ row: CaptureRow) -> Bool {
        ["TCP", "TLS", "HTTP", "SMB", "SMB2"].contains(row.proto)
    }

    /// Nom de fichier proposé à l'export : « capture-app3d-carte-1.pcapng ».
    public static func exportName(target: String) -> String {
        let cleaned = target.lowercased().map { c -> Character in
            c.isLetter || c.isNumber ? c : "-"
        }
        var s = String(cleaned)
        while s.contains("--") { s = s.replacingOccurrences(of: "--", with: "-") }
        s = s.trimmingCharacters(in: CharacterSet(charactersIn: "-"))
        return "capture-\(s.isEmpty ? "reseau" : s).pcapng"
    }

    // MARK: Filtre

    /// Message d'erreur du filtre (trois lignes), nil si valide ou vide.
    public static func filterProblem(_ text: String) -> String? {
        let t = text.trimmingCharacters(in: .whitespaces)
        if t.isEmpty { return nil }
        return checkCaptureFilter(text: t)
    }

    // MARK: Liste en direct

    /// Ajoute les lignes de `page` à `rows`, sans doublon (numéro de séquence strictement croissant)
    /// et en gardant au plus `limit` lignes. Renvoie le nombre de lignes retirées du début.
    @discardableResult
    public static func merge(_ rows: inout [CaptureRow], page: [CaptureRow], limit: Int = displayLimit) -> Int {
        var last = rows.last?.seq ?? 0
        for r in page where r.seq > last {
            rows.append(r)
            last = r.seq
        }
        guard rows.count > limit else { return 0 }
        let extra = rows.count - limit
        rows.removeFirst(extra)
        return extra
    }

    // MARK: Arbre de détails

    public struct TreeItem: Identifiable, Equatable, Sendable {
        public let id: Int
        public let label: String
        public let offset: Int
        public let length: Int
        public var children: [TreeItem]?
    }

    /// Rebâtit l'arbre à partir de la liste à plat (profondeur par ligne). `children` vaut `nil`
    /// pour une feuille (c'est ce que `OutlineGroup` attend).
    public static func tree(_ lines: [CaptureTreeLine]) -> [TreeItem] {
        struct Node { var label: String; var offset: Int; var length: Int; var children: [Int]; var id: Int }
        var nodes: [Node] = []
        var roots: [Int] = []
        var stack: [Int] = []  // indices des ancêtres courants
        for (i, l) in lines.enumerated() {
            let depth = min(Int(l.depth), stack.count)
            stack.removeLast(stack.count - depth)
            nodes.append(Node(label: l.label, offset: Int(l.offset), length: Int(l.len), children: [], id: i))
            if let parent = stack.last { nodes[parent].children.append(i) } else { roots.append(i) }
            stack.append(i)
        }
        func build(_ i: Int) -> TreeItem {
            let n = nodes[i]
            return TreeItem(
                id: n.id, label: n.label, offset: n.offset, length: n.length,
                children: n.children.isEmpty ? nil : n.children.map(build))
        }
        return roots.map(build)
    }

    // MARK: Vidage hexadécimal

    public struct HexLine: Identifiable, Equatable, Sendable {
        public let id: Int
        /// « 0010 ».
        public let offset: String
        /// 16 cases de « 3a » ou « ·· » (au-delà de la fin), séparées par une espace, un blanc de plus au milieu.
        public let hex: String
        /// Les octets imprimables, « . » sinon.
        public let ascii: String
        /// Plage de colonnes (0...15) en surbrillance, nil si aucune.
        public let highlight: ClosedRange<Int>?
    }

    public static func hexLines(_ bytes: [UInt8], highlight: Range<Int>? = nil) -> [HexLine] {
        var out: [HexLine] = []
        var start = 0
        while start < bytes.count {
            let chunk = bytes[start..<min(start + 16, bytes.count)]
            var hex = ""
            for i in 0..<16 {
                if i == 8 { hex += " " }
                hex += i < chunk.count ? String(format: "%02x", chunk[chunk.startIndex + i]) : "  "
                if i < 15 { hex += " " }
            }
            let ascii = String(chunk.map { (0x20...0x7e).contains($0) ? Character(UnicodeScalar($0)) : "." })
            var hl: ClosedRange<Int>?
            if let h = highlight, !h.isEmpty {
                let lo = max(h.lowerBound, start), hi = min(h.upperBound, start + chunk.count)
                if lo < hi { hl = (lo - start)...(hi - start - 1) }
            }
            out.append(
                HexLine(id: start / 16, offset: String(format: "%04x", start), hex: hex, ascii: ascii, highlight: hl))
            start += 16
        }
        return out
    }

    // MARK: Flux TCP

    public struct StreamBlock: Identifiable, Equatable, Sendable {
        public let id: Int
        /// 0 : client vers serveur, 1 : serveur vers client.
        public let dir: Int
        public let text: String
        /// Octets manquants juste avant (retransmission perdue, paquet non capturé).
        public let gapBefore: UInt64
    }

    /// Texte lisible d'un morceau : UTF-8 si valide, sinon les octets non imprimables deviennent « . ».
    public static func printable(_ data: [UInt8]) -> String {
        if let s = String(bytes: data, encoding: .utf8),
            !s.unicodeScalars.contains(where: { $0.value < 0x20 && $0 != "\n" && $0 != "\r" && $0 != "\t" })
        {
            return s
        }
        return String(
            data.map { b -> Character in
                if b == 0x0a || b == 0x09 { return Character(UnicodeScalar(b)) }
                return (0x20...0x7e).contains(b) ? Character(UnicodeScalar(b)) : "."
            })
    }

    /// Blocs affichables du flux ; `hex` : vidage hexadécimal au lieu du texte.
    public static func streamBlocks(_ info: CaptureStreamInfo, hex: Bool) -> [StreamBlock] {
        info.chunks.enumerated().map { i, c in
            let text: String
            if hex {
                text = hexLines([UInt8](c.data)).map { "\($0.offset)  \($0.hex)  \($0.ascii)" }.joined(separator: "\n")
            } else {
                text = printable([UInt8](c.data))
            }
            return StreamBlock(id: i, dir: Int(c.dir), text: text, gapBefore: c.gapBefore)
        }
    }

    public static func streamTitle(_ s: CaptureStreamInfo) -> String {
        "\(s.client) ⇄ \(s.server) · \(s.packets) paquets · "
            + "\(networkBytesText(bytes: s.clientBytes)) vers le serveur, \(networkBytesText(bytes: s.serverBytes)) vers le client"
            + (s.truncated ? " · flux tronqué (limite d'affichage)" : "")
    }

    /// Texte brut complet du flux (copie dans le presse-papiers).
    public static func streamPlainText(_ info: CaptureStreamInfo) -> String {
        streamBlocks(info, hex: false).map(\.text).joined()
    }

    // MARK: Wireshark

    private static let wiresharkCandidates = [
        "/Applications/Wireshark.app", "\(NSHomeDirectory())/Applications/Wireshark.app",
    ]

    /// Chemin de Wireshark s'il est installé (le bouton « Ouvrir dans Wireshark » est masqué sinon).
    public static func wiresharkPath(exists: (String) -> Bool = { FileManager.default.fileExists(atPath: $0) }) -> String? {
        wiresharkCandidates.first(where: exists)
    }

    // MARK: Démarrage

    /// Raison pour laquelle on ne peut pas démarrer (nil : possible).
    public static func startBlock(vmRunning: Bool, isNetworkScope: Bool) -> String? {
        if !isNetworkScope && !vmRunning { return "Démarrez la VM : une capture ne voit que le trafic de ses cartes en marche." }
        return nil
    }
}

/// Ce que la fenêtre « Capture » observe : une VM (toutes ses cartes ou une seule) ou un réseau.
/// Sert d'identifiant de fenêtre (une fenêtre par cible).
public struct CaptureWindowTarget: Codable, Hashable, Sendable {
    public var vm: String?
    public var network: String?

    public init(vm: String) { self.vm = vm }
    public init(network: String) { self.network = network }

    public var title: String {
        if let vm { return "Capture · \(vm)" }
        return "Capture · réseau \(network ?? "?")"
    }

    public var isNetwork: Bool { vm == nil }
}
