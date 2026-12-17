import Foundation

/// Textes et règles (purs, testables) de l'étape 15d : qualité du lien (latence, gigue, perte,
/// débit) et sortie imposée (interface du Mac, proxy SOCKS5 / HTTP, coupure de sécurité).
extension NetworkLogic {
    // MARK: Qualité du lien

    /// Profils proposés dans le menu, dans l'ordre (le dernier ouvre les réglages libres).
    public static let shapeProfileOrder = ["none", "3g", "4g", "wifi_poor", "satellite", "lossy10"]

    public static func shapeProfileTitle(_ id: String) -> String {
        switch id {
        case "none": return "Aucun"
        case "3g": return "3G"
        case "4g": return "4G"
        case "wifi_poor": return "Wi-Fi médiocre"
        case "satellite": return "Satellite"
        case "lossy10": return "Ligne perdue à 10 %"
        default: return "Personnalisé"
        }
    }

    /// Libellé du menu : « Qualité du lien : 4G ».
    public static func shapeMenuTitle(_ s: ShapeInfo) -> String {
        "Qualité du lien : \(shapeProfileTitle(s.profile))"
    }

    public static func isShapeNone(_ s: ShapeInfo) -> Bool { s.profile == "none" }

    /// « 100 ms ± 20 ms, 0,5 % de perte, 1,5 Mbit/s » ; « aucune dégradation ».
    public static func shapeDirText(_ d: ShapeDirInfo) -> String {
        var parts: [String] = []
        if d.latencyMs > 0 || d.jitterMs > 0 {
            parts.append(d.jitterMs > 0 ? "\(d.latencyMs) ms ± \(d.jitterMs) ms" : "\(d.latencyMs) ms")
        }
        if d.lossPct > 0 { parts.append("\(percentText(d.lossPct)) de perte") }
        if d.rateKbit > 0 { parts.append(rateText(UInt64(d.rateKbit) * 1000)) }
        if d.duplicatePct > 0 { parts.append("\(percentText(d.duplicatePct)) dupliqués") }
        if d.reorderPct > 0 { parts.append("\(percentText(d.reorderPct)) réordonnés") }
        return parts.isEmpty ? "aucune dégradation" : parts.joined(separator: ", ")
    }

    /// « sortant : …  ·  entrant : … » (ou une seule description si les deux sens sont identiques).
    public static func shapeSummary(_ s: ShapeInfo) -> String {
        if isShapeNone(s) { return "Lien sans dégradation." }
        if s.out == s.inn { return "Dans les deux sens : \(shapeDirText(s.out))" }
        return "Sortant (VM → réseau) : \(shapeDirText(s.out)) · entrant (réseau → VM) : \(shapeDirText(s.inn))"
    }

    public static func percentText(_ v: Float) -> String {
        let t = v == v.rounded() ? String(format: "%.0f", v) : String(format: "%.2f", v)
        var s = t
        if s.contains(".") {
            while s.hasSuffix("0") { s.removeLast() }
            if s.hasSuffix(".") { s.removeLast() }
        }
        return s.replacingOccurrences(of: ".", with: ",") + " %"
    }

    /// Compteurs en direct : « 1 204 paquets retardés · 12 perdus volontairement ».
    public static func shapeLiveText(_ l: ShapeLive?) -> String? {
        guard let l else { return nil }
        let delayed = l.out.delayed + l.inn.delayed
        let lost = l.out.lost + l.inn.lost
        let full = l.out.lostRate + l.inn.lostRate
        var parts = ["\(delayed) paquet\(delayed > 1 ? "s" : "") retardé\(delayed > 1 ? "s" : "")"]
        parts.append("\(lost) perdu\(lost > 1 ? "s" : "") volontairement")
        if full > 0 { parts.append("\(full) perdu\(full > 1 ? "s" : "") (file du débit pleine)") }
        return parts.joined(separator: " · ")
    }

    /// Champs du formulaire « Personnalisé » (un sens) en texte.
    public struct ShapeForm: Equatable, Sendable {
        public var latency = ""
        public var jitter = ""
        public var loss = ""
        public var rateKbit = ""
        public var duplicate = ""
        public var reorder = ""
        public init() {}
        public init(_ d: ShapeDirInfo) {
            latency = d.latencyMs == 0 ? "" : String(d.latencyMs)
            jitter = d.jitterMs == 0 ? "" : String(d.jitterMs)
            loss = d.lossPct == 0 ? "" : String(d.lossPct)
            rateKbit = d.rateKbit == 0 ? "" : String(d.rateKbit)
            duplicate = d.duplicatePct == 0 ? "" : String(d.duplicatePct)
            reorder = d.reorderPct == 0 ? "" : String(d.reorderPct)
        }
    }

    private static func number(_ s: String) -> Double? {
        let t = s.trimmingCharacters(in: .whitespaces).replacingOccurrences(of: ",", with: ".")
        return t.isEmpty ? 0 : Double(t)
    }

    /// Convertit un formulaire en réglage, ou renvoie la raison du refus.
    public static func parseShapeForm(_ f: ShapeForm) -> Result<ShapeDirInfo, ShapeFormError> {
        func whole(_ s: String, _ name: String, max: Double) -> Result<UInt32, ShapeFormError> {
            guard let v = number(s), v >= 0, v == v.rounded(), v <= max else {
                return .failure(.init(message: "\(name) : un nombre entier de 0 à \(Int(max)) est attendu."))
            }
            return .success(UInt32(v))
        }
        func pct(_ s: String, _ name: String) -> Result<Float, ShapeFormError> {
            guard let v = number(s), v >= 0, v <= 100 else {
                return .failure(.init(message: "\(name) : un pourcentage de 0 à 100 est attendu."))
            }
            return .success(Float(v))
        }
        do {
            let lat = try whole(f.latency, "Latence (ms)", max: 60_000).get()
            let jit = try whole(f.jitter, "Gigue (ms)", max: 60_000).get()
            let loss = try pct(f.loss, "Perte").get()
            let rate = try whole(f.rateKbit, "Débit (kbit/s)", max: 10_000_000).get()
            let dup = try pct(f.duplicate, "Duplication").get()
            let reo = try pct(f.reorder, "Réordonnancement").get()
            if rate != 0 && rate < 8 { return .failure(.init(message: "Débit : 8 kbit/s au moins (vide : illimité).")) }
            if reo > 0 && lat == 0 {
                return .failure(.init(message: "Le réordonnancement exige une latence."))
            }
            return .success(
                ShapeDirInfo(
                    latencyMs: lat, jitterMs: jit, lossPct: loss, rateKbit: rate, duplicatePct: dup, reorderPct: reo))
        } catch let e as ShapeFormError {
            return .failure(e)
        } catch {
            return .failure(.init(message: "Réglage invalide."))
        }
    }

    public struct ShapeFormError: Error, Equatable, Sendable {
        public let message: String
    }

    // MARK: Sortie

    public enum EgressHealth: Equatable, Sendable { case normal, active, blocked, unknown }

    /// Libellé du menu : « Sortie : Wi-Fi (en0) », « Sortie : SOCKS5 127.0.0.1:1080 ».
    public static func egressMenuTitle(_ e: EgressInfo, interfaces: [NetInterface]) -> String {
        "Sortie : \(egressTitle(e, interfaces: interfaces))"
    }

    public static func egressTitle(_ e: EgressInfo, interfaces: [NetInterface]) -> String {
        switch e.mode {
        case "interface": return interfaces.first { $0.name == e.host }?.label ?? "Interface \(e.host)"
        case "socks5": return "SOCKS5 \(e.host):\(e.port)"
        case "http": return "HTTP CONNECT \(e.host):\(e.port)"
        default: return "Normale (Mac)"
        }
    }

    public static func egressHealth(_ e: EgressInfo, live: EgressLive?, running: Bool) -> EgressHealth {
        if e.mode == "default" { return .normal }
        guard running, let live else { return .unknown }
        return live.ok ? .active : .blocked
    }

    /// Texte de l'indicateur d'état de la sortie (et de la coupure de sécurité).
    public static func egressStatusText(_ e: EgressInfo, live: EgressLive?, running: Bool) -> String {
        switch egressHealth(e, live: live, running: running) {
        case .normal: return "Sortie normale"
        case .unknown: return "Sortie imposée — état affiché quand la VM tourne"
        case .active: return "Sortie imposée active"
        case .blocked:
            let why = live?.reason ?? ""
            return "COUPURE DE SÉCURITÉ — trafic bloqué" + (why.isEmpty ? "" : " (\(why))")
        }
    }

    /// Détails : « 12 flux ouverts · 3 refusés · 2 coupés · UDP par le proxy ».
    public static func egressLiveText(_ live: EgressLive?) -> String? {
        guard let l = live else { return nil }
        var parts = ["\(l.opened) flux ouvert\(l.opened > 1 ? "s" : "")"]
        if l.refused > 0 { parts.append("\(l.refused) refusé\(l.refused > 1 ? "s" : "") par la coupure") }
        if l.cut > 0 { parts.append("\(l.cut) coupé\(l.cut > 1 ? "s" : "")") }
        if l.udp == true { parts.append("UDP par le proxy") }
        if l.udp == false { parts.append("UDP bloqué (le proxy ne le permet pas)") }
        return parts.joined(separator: " · ")
    }

    public static let egressNotice =
        "Le trafic de cette carte sort par l'interface ou le proxy choisi, jamais autrement : si l'interface disparaît ou si le proxy ne répond plus, le trafic est bloqué (coupure de sécurité) et reprend tout seul au retour. Le DNS de la VM suit la même sortie (résolveur 1.1.1.1 par défaut), sans passer par le Mac."

    public static let egressSharedOnly =
        "La sortie par interface ou proxy n'existe que sur les réseaux Partagés (avec accès Internet par le Mac)."

    /// Interfaces proposées : celles qui ont un lien d'abord, la route par défaut annotée.
    public static func interfaceMenuTitle(_ i: NetInterface) -> String {
        var t = i.label
        if i.isDefault { t += " · route par défaut" }
        if !i.up { t += " · sans lien" }
        return t
    }

    public static func interfaceIcon(_ i: NetInterface) -> String {
        switch i.kind {
        case "wifi": return "wifi"
        case "ethernet": return "cable.connector.horizontal"
        case "vpn": return "lock.shield"
        case "tailscale": return "network.badge.shield.half.filled"
        case "warp": return "cloud"
        default: return "network"
        }
    }

    /// Formulaire du proxy : renvoie la raison du refus. `host` : nom ou IPv4 ; `port` 1…65535.
    public static func proxyProblem(host: String, port: String, user: String, password: String, hasStoredPassword: Bool)
        -> String?
    {
        let h = host.trimmingCharacters(in: .whitespaces)
        if h.isEmpty || h.contains(" ") { return "Hôte du proxy : un nom ou une adresse (127.0.0.1) est attendu." }
        guard let p = UInt16(port.trimmingCharacters(in: .whitespaces)), p > 0 else {
            return "Port du proxy : un nombre de 1 à 65535."
        }
        _ = p
        let u = user.trimmingCharacters(in: .whitespaces)
        if u.utf8.count > 255 { return "Nom d'utilisateur trop long (255 octets au plus)." }
        if !u.isEmpty && password.isEmpty && !hasStoredPassword {
            return "Saisissez le mot de passe du proxy (rangé dans le Trousseau, jamais dans un fichier)."
        }
        return nil
    }

    public static func dnsProblem(_ s: String) -> String? {
        let t = s.trimmingCharacters(in: .whitespaces)
        if t.isEmpty { return nil }
        let o = t.split(separator: ".", omittingEmptySubsequences: false)
        let ok = o.count == 4 && o.allSatisfy { Int($0).map { (0...255).contains($0) } ?? false }
        return ok ? nil : "Résolveur DNS : une adresse IPv4 (1.1.1.1) est attendue, ou laissez vide."
    }

    public static let keychainNote =
        "Le mot de passe est rangé dans le Trousseau macOS ; il n'est écrit ni dans la configuration de la VM ni dans un journal."
}
