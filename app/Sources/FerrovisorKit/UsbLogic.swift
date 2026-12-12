import Foundation

/// Règles et textes (purs, testables) du menu « Périphériques » et de l'invite de nouvel appareil.
public enum UsbLogic {
    /// `vvvv:pppp` en hexadécimal.
    public static func hexID(_ d: UsbDeviceInfo) -> String {
        String(format: "%04x:%04x", d.vendorId, d.productId)
    }

    /// Identité d'un branchement : le même appareil rebranché ailleurs compte comme un nouvel
    /// appareil (autre emplacement).
    public static func key(_ d: UsbDeviceInfo) -> String { "\(hexID(d))@\(d.location)" }

    /// Désignation donnée au cœur Rust : l'emplacement (distingue deux appareils identiques).
    public static func selector(_ d: UsbDeviceInfo) -> String { d.location }

    /// Appareils apparus depuis `known`, connectables et sans règle (la règle est appliquée par
    /// QEMU lui-même) : candidats à l'invite « Mac ou Windows ».
    public static func newlyPlugged(known: Set<String>, current: [UsbDeviceInfo]) -> [UsbDeviceInfo] {
        current.filter { !known.contains(key($0)) && $0.verdict == .ok && !$0.rule && !$0.attached }
    }

    /// Titre d'une entrée du menu.
    public static func menuTitle(_ d: UsbDeviceInfo) -> String {
        let vendor = d.vendorName.trimmingCharacters(in: .whitespaces)
        let base = vendor.isEmpty || d.name.localizedCaseInsensitiveContains(vendor) ? d.name : "\(d.name) (\(vendor))"
        return "\(base) — \(hexID(d))"
    }

    /// Pourquoi l'entrée est grisée ; `nil` : cochable. `running` : la VM tourne.
    public static func disabledReason(_ d: UsbDeviceInfo, running: Bool) -> String? {
        if !running { return "La VM doit être en cours d'exécution." }
        if d.attached { return nil }  // on peut toujours rendre l'appareil au Mac
        switch d.verdict {
        case .ok: return nil
        case .refused: return d.reason ?? "Appareil refusé par sécurité."
        case .needsCapture: return d.reason ?? "macOS garde cet appareil (pilote noyau)."
        }
    }

    /// Les volumes montés d'un stockage doivent être démontés avant la connexion.
    public static func unmountPrompt(_ d: UsbDeviceInfo) -> String? {
        guard !d.mounted.isEmpty else { return nil }
        return "« \(d.name) » contient des volumes ouverts sur le Mac (\(d.mounted.joined(separator: ", "))). "
            + "Ils seront démontés avant la connexion ; rien n'est perdu si aucun fichier n'est ouvert."
    }

    // MARK: Assistant USB privilégié (phase 9b)

    /// Titre du bouton d'installation ; `nil` : l'assistant est installé et à jour.
    public static func helperInstallTitle(_ h: UsbHelperInfo) -> String? {
        switch h.kind {
        case .ready: nil
        case .outdated: "Mettre à jour l'assistant USB…"
        case .notInstalled, .notRunning: "Installer l'assistant USB…"
        }
    }

    /// Ligne d'état de l'assistant (menu USB).
    public static func helperStatusLine(_ h: UsbHelperInfo) -> String {
        switch h.kind {
        case .ready: "Assistant USB : prêt (version \(h.version))"
        case .outdated: "Assistant USB : version \(h.version) installée, \(h.expected) attendue"
        case .notRunning: "Assistant USB : installé mais injoignable"
        case .notInstalled: "Assistant USB : non installé (clés USB, audio… restent sur le Mac)"
        }
    }

    /// Texte entre apostrophes pour `sh` (les apostrophes internes sont fermées/rouvertes).
    public static func shellQuote(_ s: String) -> String {
        "'" + s.replacingOccurrences(of: "'", with: "'\\''") + "'"
    }

    /// Commande d'installation : le script embarqué, le binaire embarqué, l'utilisateur autorisé.
    public static func installCommand(script: String, binary: String, uid: UInt32) -> String {
        "\(shellQuote(script)) --binary \(shellQuote(binary)) --uid \(uid)"
    }

    /// Source AppleScript qui lance `command` avec l'autorisation administrateur standard de macOS
    /// (une demande de mot de passe, une fois).
    public static func osascriptSource(_ command: String, prompt: String) -> String {
        func esc(_ s: String) -> String {
            s.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\"")
        }
        return "do shell script \"\(esc(command))\" with prompt \"\(esc(prompt))\" with administrator privileges"
    }

    /// Texte de l'invite quand un appareil est branché pendant que Windows a le focus.
    public static func promptText(_ d: UsbDeviceInfo, vm: String) -> (title: String, info: String) {
        (
            "« \(d.name) » vient d'être branché",
            "Voulez-vous le connecter à Windows (« \(vm) ») ou le garder sur le Mac ?"
        )
    }
}
