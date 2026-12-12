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

    /// Texte de l'invite quand un appareil est branché pendant que Windows a le focus.
    public static func promptText(_ d: UsbDeviceInfo, vm: String) -> (title: String, info: String) {
        (
            "« \(d.name) » vient d'être branché",
            "Voulez-vous le connecter à Windows (« \(vm) ») ou le garder sur le Mac ?"
        )
    }
}
