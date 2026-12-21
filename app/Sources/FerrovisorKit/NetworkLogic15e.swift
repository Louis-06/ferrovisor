import Foundation

/// Logique pure (testable) de l'étape 15e : ponts, hôte seul, assistant réseau privilégié.
public enum NetHelperLogic {
    /// Types de réseau qui exigent l'assistant réseau.
    public static func needsHelper(_ kind: NetworkKind) -> Bool { kind == .bridge || kind == .hostOnly }

    /// Titre de l'état de l'assistant (`state` : `not_installed`, `not_running`, `outdated`, `ready`).
    public static func helperTitle(_ s: NetHelperStatus) -> String {
        switch s.state {
        case "ready": return "Assistant réseau prêt (version \(s.version ?? "?"))"
        case "outdated": return "Assistant réseau à mettre à jour (version \(s.version ?? "?") installée)"
        case "not_running": return "Assistant réseau installé mais injoignable"
        default: return "Assistant réseau non installé"
        }
    }

    /// Ce que fait l'assistant, dit avant toute installation.
    public static let helperExplanation =
        "L'assistant réseau est un petit programme lancé en administrateur (démon launchd) qui fait une seule chose : ouvrir pour Ferrovisor une interface vmnet (pont sur une interface du Mac, ou « hôte seul ») et lui relayer les trames des VM. Il n'exécute aucune commande, ne change aucun réglage du Mac, n'accepte que votre compte et le démon réseau de Ferrovisor, refuse tout ce qui n'est pas une interface Ethernet ou Wi-Fi physique, et journalise dans /Library/Logs/Ferrovisor. macOS vous demandera votre mot de passe administrateur ; Ferrovisor ne le voit jamais."

    public static func sandboxNote(_ s: NetHelperStatus) -> String? {
        s.ready && !s.sandboxed ? "Attention : l'assistant tourne sans bac à sable (installation de diagnostic)." : nil
    }

    /// Libellé d'une interface dans le menu : « USB 10/100/1000 LAN (en7) · Ethernet USB ».
    public static func interfaceTitle(_ i: BridgeInterface) -> String {
        var t = i.label
        if i.usb { t += " · Ethernet USB" }
        if i.kind == "wifi" { t += " · Wi-Fi" }
        if !i.up { t += " · sans lien" }
        return t
    }

    /// Avertissement affiché sous le menu pour l'interface choisie ; `nil` : rien à dire.
    public static func interfaceWarning(_ i: BridgeInterface) -> String? {
        if i.isDefault {
            return "Cette interface porte la connexion du Mac à Internet : un pont dessus peut gêner le Mac. Préférez un adaptateur dédié."
        }
        if i.kind == "wifi" {
            return "Pont Wi-Fi : beaucoup de points d'accès refusent les adresses MAC des VM. Non confirmé sur ce Mac ; préférez un adaptateur Ethernet USB."
        }
        if i.usb {
            return "Adaptateur Ethernet USB : idéal pour un réseau dédié aux VM (laissez-le sans configuration réseau côté Mac)."
        }
        return nil
    }

    /// Interfaces triées : adaptateurs USB d'abord, puis actifs, puis par nom.
    public static func sortedInterfaces(_ l: [BridgeInterface]) -> [BridgeInterface] {
        l.sorted {
            if $0.usb != $1.usb { return $0.usb }
            if $0.up != $1.up { return $0.up }
            return ($0.name.count, $0.name) < ($1.name.count, $1.name)
        }
    }

    /// Interface proposée par défaut : un adaptateur USB actif, sinon aucune (ne jamais deviner
    /// le Wi-Fi qui porte la connexion).
    public static func defaultInterface(_ l: [BridgeInterface]) -> String? {
        l.first { $0.usb && $0.up && !$0.isDefault }?.name ?? l.first { $0.usb && !$0.isDefault }?.name
    }

    /// Réseau déjà utilisé par une interface (un pont par interface).
    public static func interfaceTaken(_ name: String, networks: [NetworkSummary]) -> String? {
        networks.first { $0.kind == .bridge && $0.interface == name }?.name
    }

    /// Validation de la feuille de création ; `nil` si tout va bien.
    public static func createProblem(
        kind: NetworkKind, interface: String?, subnet: String, networks: [NetworkSummary]
    ) -> String? {
        switch kind {
        case .bridge:
            guard let i = interface, !i.isEmpty else { return "Choisissez l'interface du pont." }
            if let other = interfaceTaken(i, networks: networks) { return "L'interface \(i) est déjà utilisée par le pont « \(other) »." }
            return nil
        case .hostOnly:
            return subnetProblem(subnet)
        default:
            return nil
        }
    }

    /// Sous-réseau vide (automatique) ou `a.b.c.0/24`.
    public static func subnetProblem(_ s: String) -> String? {
        let t = s.trimmingCharacters(in: .whitespaces)
        if t.isEmpty { return nil }
        let parts = t.split(separator: "/", omittingEmptySubsequences: false)
        guard parts.count == 2, parts[1] == "24" else { return "Sous-réseau attendu : a.b.c.0/24." }
        let o = parts[0].split(separator: ".", omittingEmptySubsequences: false).compactMap { UInt8($0) }
        guard o.count == 4, o[3] == 0 else { return "Sous-réseau attendu : a.b.c.0/24." }
        let privateNet = o[0] == 10 || (o[0] == 172 && (16..<32).contains(o[1])) || (o[0] == 192 && o[1] == 168)
        return privateNet ? nil : "Adresses privées seulement (10.x, 172.16-31.x, 192.168.x)."
    }

    /// Modèles de pare-feu proposés : sur un pont ou un hôte seul, il n'y a pas de passerelle
    /// Ferrovisor, donc seuls « tout autoriser » et « coupé » existent.
    public static func firewallTemplates(for kind: NetworkKind?) -> Set<String> {
        guard let k = kind, needsHelper(k) else { return ["allow_all", "internet_only", "local_blocked", "cut"] }
        return ["allow_all", "cut"]
    }

    /// Texte d'état de l'interface d'un réseau en pont ou hôte seul.
    public static func uplinkText(_ u: NetworkUplink?) -> String {
        guard let u else { return "" }
        if !u.connected { return "Interface non ouverte : \(u.message)" }
        var t = "Interface ouverte (\(u.backend ?? "?")"
        if let i = u.interface { t += " sur \(i)" }
        t += ", MAC \(u.mac ?? "?"), MTU \(u.mtu))"
        if let a = u.startAddress, let b = u.endAddress, let m = u.subnetMask { t += " · plage \(a)–\(b), masque \(m)" }
        return t
    }

    // MARK: Installation par la demande de mot de passe de macOS

    /// Quote une chaîne pour un shell (apostrophes).
    public static func shellQuote(_ s: String) -> String {
        "'" + s.replacingOccurrences(of: "'", with: "'\\''") + "'"
    }

    /// Commande lancée avec les droits administrateur : script embarqué, binaire embarqué, uid de
    /// l'utilisateur courant (le script ne prend jamais root comme utilisateur autorisé).
    public static func installCommand(script: String, binary: String, uid: UInt32, noSandbox: Bool = false) -> String {
        "\(shellQuote(script)) --binary \(shellQuote(binary)) --uid \(uid)" + (noSandbox ? " --no-sandbox" : "")
    }

    public static func uninstallCommand(script: String, purgeLogs: Bool = false) -> String {
        shellQuote(script) + (purgeLogs ? " --purge-logs" : "")
    }

    /// Commande de l'installateur Rust (`fv-net-helper-setup`, sans shell, étape 19d) : le même
    /// résultat que `installCommand`, avec `--uid` toujours explicite.
    public static func setupInstallCommand(setup: String, binary: String, uid: UInt32, noSandbox: Bool = false) -> String {
        "\(shellQuote(setup)) install --binary \(shellQuote(binary)) --uid \(uid)" + (noSandbox ? " --no-sandbox" : "")
    }

    public static func setupUninstallCommand(setup: String, purgeLogs: Bool = false) -> String {
        "\(shellQuote(setup)) uninstall" + (purgeLogs ? " --purge-logs" : "")
    }

    /// Source AppleScript qui lance `command` avec la demande de mot de passe d'administrateur de
    /// macOS (l'utilisateur le tape lui-même dans la fenêtre du système).
    public static func appleScript(forShellCommand command: String, prompt: String) -> String {
        func esc(_ s: String) -> String {
            s.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\"")
        }
        return "do shell script \"\(esc(command))\" with prompt \"\(esc(prompt))\" with administrator privileges"
    }

    /// Le script et le binaire embarqués ne sont lancés que s'ils sont dans le bundle de l'app.
    public static func isInside(_ path: String, bundleResources: String) -> Bool {
        let base = (bundleResources as NSString).standardizingPath
        let p = (path as NSString).standardizingPath
        return p.hasPrefix(base + "/") && !p.contains("..")
    }
}
