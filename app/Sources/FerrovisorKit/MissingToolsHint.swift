import Foundation

/// Commande proposée par le bandeau « Outils manquants » (`fvctl doctor` côté terminal).
///
/// Étape 17h : plus aucun outil de l'ancien moteur n'est réclamé. `smbd` (fourni par `samba`) donne un
/// `brew install` ; ceux que Ferrovisor construit lui-même (`fv-vmm`, firmware, `swtpm` depuis
/// l'étape 19g, pile 3D) renvoient au script ou à la commande de construction.
public enum MissingToolsHint {
    /// Paquet Homebrew d'un outil du diagnostic (`nil` : pas un paquet Homebrew).
    static func brewPackage(for name: String) -> String? {
        switch name {
        case "smbd": "samba"
        default: nil
        }
    }

    /// Script de construction d'un outil du diagnostic (`nil` : aucun).
    static func buildScript(for name: String) -> String? {
        switch name {
        case "fv-vmm": "scripts/build-vmm.sh"
        case "swtpm": "cargo xtask tpm --install"
        case "firmware Ferrovisor": "scripts/build-firmware.sh"
        case "pile 3D": "scripts/build-3d-stack.sh"
        default: nil
        }
    }

    /// Commande(s) à copier pour les outils manquants (vide si rien d'installable).
    public static func command(for missing: [ToolCheck]) -> String {
        var parts: [String] = []
        let packages = missing.compactMap { brewPackage(for: $0.name) }
        if !packages.isEmpty { parts.append("brew install " + packages.joined(separator: " ")) }
        parts += missing.compactMap { buildScript(for: $0.name) }
        return parts.joined(separator: " ; ")
    }
}
