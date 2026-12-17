import Foundation

/// Formulaire d'ajout d'un tunnel (valeurs saisies telles quelles ; la validation est dans `TunnelLogic`).
public struct TunnelForm: Equatable, Sendable {
    public enum Kind: String, CaseIterable, Sendable {
        case cloudflareQuick = "cloudflare-quick"
        case cloudflareNamed = "cloudflare-named"
        case tailscaleServe = "tailscale-serve"
    }
    public enum Mode: String, CaseIterable, Sendable {
        case tcp, https, http
    }

    public var kind: Kind = .cloudflareQuick
    public var port = ""
    public var nic: UInt32 = 0
    public var hostname = ""
    public var token = ""
    public var mode: Mode = .tcp
    public var listenPort = ""
    public var funnel = false
    public var httpsBackend = false
    public var autostart = true
    public var confirmPublic = false

    public init() {}
}

/// Textes et règles (purs, testables) de la section « Tunnels » d'une VM (étape 15f).
public enum TunnelLogic {
    public static func kindTitle(_ k: TunnelForm.Kind) -> String {
        switch k {
        case .cloudflareQuick: return "Cloudflare, tunnel rapide (sans compte)"
        case .cloudflareNamed: return "Cloudflare, tunnel nommé (jeton)"
        case .tailscaleServe: return "Tailscale (tailnet)"
        }
    }

    /// Titre d'un tunnel de la liste : « Cloudflare rapide », « Cloudflare nommé · app.exemple.fr »…
    public static func title(_ t: TunnelItem) -> String {
        switch t.kind {
        case "cloudflare-quick": return "Cloudflare rapide"
        case "cloudflare-named": return "Cloudflare nommé" + (t.hostname.map { " · \($0)" } ?? "")
        case "tailscale-funnel": return "Tailscale Funnel (public)"
        default: return "Tailscale \(t.mode ?? "tcp")"
        }
    }

    /// « port 80 de la carte 1 » (la carte n'est dite que s'il y en a plusieurs).
    public static func targetText(_ t: TunnelItem, multipleNics: Bool) -> String {
        "port \(t.port)" + (multipleNics ? " de la carte \(t.nic + 1)" : "")
    }

    public static func stateTitle(_ state: String) -> String {
        switch state {
        case "connected": return "Connecté"
        case "starting": return "Démarrage…"
        case "waiting": return "En attente"
        case "error": return "Erreur"
        default: return "Arrêté"
        }
    }

    public static func stateIcon(_ state: String) -> String {
        switch state {
        case "connected": return "checkmark.circle.fill"
        case "starting", "waiting": return "hourglass"
        case "error": return "exclamationmark.triangle.fill"
        default: return "stop.circle"
        }
    }

    /// Ligne d'état : état, puis le détail (cause d'une erreur, attente, relances).
    public static func stateLine(_ t: TunnelItem) -> String {
        var s = stateTitle(t.state)
        if t.state == "stopped", !t.vmRunning { return "Arrêté (VM arrêtée)" }
        if !t.detail.isEmpty { s += " : \(t.detail)" }
        if t.restarts > 0, t.state != "error" { s += " (\(t.restarts) relance\(t.restarts > 1 ? "s" : ""))" }
        return s
    }

    public static func modeTitle(autostart: Bool) -> String { autostart ? "Toujours (avec la VM)" : "À la demande" }

    /// Le tunnel peut-il être lancé maintenant ? Sinon la raison.
    public static func startBlock(_ t: TunnelItem) -> String? {
        if !t.toolOk { return t.toolProblem ?? "Outil manquant." }
        if !t.vmRunning { return "Démarrez la VM : un tunnel ne tourne que pendant que la VM tourne." }
        if t.kind == "cloudflare-named" && !t.hasToken { return "Jeton absent du Trousseau." }
        return nil
    }

    public static func canStop(_ t: TunnelItem) -> Bool { t.state != "stopped" }

    /// L'URL ou l'adresse à copier.
    public static func copyText(_ t: TunnelItem) -> String? {
        guard t.state == "connected" || t.state == "starting" else { return nil }
        return t.url
    }

    /// Avertissement permanent d'un tunnel public.
    public static let publicWarning =
        "Ce service est PUBLIC sur Internet : toute personne qui connaît l'URL peut l'atteindre, sans authentification de Ferrovisor. Seuls HTTP et HTTPS sont relayés. Protégez le service (mot de passe, Cloudflare Access)."

    public static let tailnetNote =
        "Visible seulement des appareils de votre tailnet Tailscale."

    /// Message quand un outil manque : la commande d'installation suggérée, rien n'est installé par Ferrovisor.
    public static func toolMissingText(_ tool: TunnelTool) -> String? {
        guard tool.path == nil else { return tool.problem }
        return tool.problem ?? "\(tool.name) introuvable."
    }

    public static func toolSummary(_ tool: TunnelTool) -> String {
        guard let p = tool.path else { return "\(tool.name) : non installé" }
        var s = "\(tool.name) : \(p)"
        if let v = tool.version { s += " (\(v))" }
        return s
    }

    /// Origine du chemin affiché : « chemin choisi » ou « détecté automatiquement ».
    public static func toolSourceText(_ tool: TunnelTool) -> String {
        guard tool.path != nil else { return "introuvable" }
        return tool.configured ? "chemin choisi" : "détecté automatiquement"
    }

    /// Titre du bouton de choix d'un chemin.
    public static func toolChooseTitle(_ tool: TunnelTool) -> String {
        tool.path == nil ? "Choisir \(tool.name)…" : "Changer…"
    }

    /// Vérification légère d'un chemin choisi dans le sélecteur de fichiers (le cœur revérifie :
    /// fichier exécutable, nom attendu, `--version`). Renvoie la raison du refus.
    public static func toolPathProblem(tool: String, path: String) -> String? {
        guard path.hasPrefix("/") else { return "Choisissez un fichier (chemin complet attendu)." }
        let name = (path as NSString).lastPathComponent
        let ok = name.lowercased().contains(tool.lowercased())
        return ok ? nil : "Le fichier « \(name) » ne ressemble pas à \(tool) : choisissez l'exécutable \(tool)."
    }

    public static let toolPathNote =
        "Ferrovisor ne télécharge ni n'installe rien : si l'outil est installé ailleurs que dans les dossiers habituels, indiquez son chemin."

    /// Outil nécessaire à un type de tunnel.
    public static func toolName(_ k: TunnelForm.Kind) -> String {
        k == .tailscaleServe ? "tailscale" : "cloudflared"
    }

    /// Validation du formulaire ; renvoie la raison du refus, `nil` si tout va bien.
    public static func formProblem(_ f: TunnelForm, tools: [TunnelTool]) -> String? {
        let tool = toolName(f.kind)
        if let t = tools.first(where: { $0.name == tool }) {
            if t.path == nil { return t.problem ?? "\(tool) n'est pas installé." }
        }
        guard let p = UInt16(f.port.trimmingCharacters(in: .whitespaces)), p > 0 else {
            return "Port de la VM : un nombre de 1 à 65535."
        }
        _ = p
        switch f.kind {
        case .cloudflareQuick:
            break
        case .cloudflareNamed:
            if !validHostname(f.hostname.trimmingCharacters(in: .whitespaces)) {
                return "Nom d'hôte public : minuscules, chiffres, tirets et points (ex. app.exemple.fr), tel que configuré dans Cloudflare."
            }
            if f.token.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                return "Collez le jeton du tunnel (Cloudflare Zero Trust, Réseaux, Tunnels). Il est rangé dans le Trousseau."
            }
        case .tailscaleServe:
            let lp = f.listenPort.trimmingCharacters(in: .whitespaces)
            if !lp.isEmpty, UInt16(lp).map({ $0 > 0 }) != true { return "Port côté tailnet : un nombre de 1 à 65535." }
            if f.funnel {
                if f.mode != .https { return "Funnel ne sert que le web en HTTPS." }
                let l = UInt16(lp) ?? 443
                if ![443, 8443, 10000].contains(l) { return "Funnel n'accepte que les ports 443, 8443 et 10000." }
            }
        }
        if isPublic(f) && !f.confirmPublic {
            return "Cochez la confirmation : ce service deviendra public sur Internet."
        }
        return nil
    }

    /// Le tunnel du formulaire rend-il le service public ?
    public static func isPublic(_ f: TunnelForm) -> Bool {
        f.kind != .tailscaleServe || f.funnel
    }

    public static func validHostname(_ h: String) -> Bool {
        guard h.count <= 253, h.contains(".") else { return false }
        return h.split(separator: ".", omittingEmptySubsequences: false).allSatisfy { l in
            !l.isEmpty && l.count <= 63 && !l.hasPrefix("-") && !l.hasSuffix("-")
                && l.unicodeScalars.allSatisfy { ("a"..."z").contains($0) || ("0"..."9").contains($0) || $0 == "-" }
        }
    }

    /// Faut-il relire les tunnels à ce tick (1 par seconde) ? Chaque seconde tant qu'un tunnel est en
    /// démarrage ou en attente, toutes les 3 s ensuite.
    public static func shouldReload(tick: Int, tunnels: [TunnelItem]) -> Bool {
        if tunnels.contains(where: { $0.state == "starting" || $0.state == "waiting" }) { return true }
        return tick % 3 == 0
    }

    /// Texte d'aide d'un tunnel nommé : service à indiquer dans le tableau de bord Cloudflare.
    public static func serviceHintText(_ t: TunnelItem) -> String? {
        guard let h = t.serviceHint, let host = t.hostname else { return nil }
        return "Dans Cloudflare Zero Trust, le nom d'hôte public « \(host) » doit pointer vers le service \(h) (type HTTP)."
    }
}
