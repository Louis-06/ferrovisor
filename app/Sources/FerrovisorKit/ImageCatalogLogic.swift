import Foundation

/// Avancement d'un téléchargement d'image, reçu du cœur Rust (étape 16b) : texte, fraction et
/// temps restant. Logique pure, testée dans `ImageCatalogLogicTests`.
public struct DownloadProgress: Equatable, Sendable {
    public var phase: ImagePhase
    public var done: UInt64
    public var total: UInt64
    public var bytesPerSecond: Double
    /// Hôte qui sert le fichier (vide hors téléchargement).
    public var source: String

    public init(
        phase: ImagePhase, done: UInt64, total: UInt64, bytesPerSecond: Double = 0, source: String = ""
    ) {
        self.phase = phase
        self.done = done
        self.total = total
        self.bytesPerSecond = bytesPerSecond
        self.source = source
    }

    /// Entre 0 et 1 (`nil` : taille inconnue).
    public var fraction: Double? {
        total == 0 ? nil : min(1, Double(done) / Double(total))
    }

    /// Temps restant estimé, en secondes (téléchargement seulement, débit connu).
    public var secondsRemaining: Double? {
        guard phase == .downloading, bytesPerSecond > 1, total > done else { return nil }
        return Double(total - done) / bytesPerSecond
    }

    /// Ligne affichée sous la barre : « Téléchargement : 120 Mio sur 886 Mio (14 %) · 12,0 Mio/s ·
    /// reste 1 min 3 s ».
    public var line: String {
        let what: String
        switch phase {
        case .connecting: return "Connexion au serveur…"
        case .downloading: what = "Téléchargement"
        case .verifying: what = "Vérification de la somme"
        case .extracting: what = "Extraction"
        }
        var parts = ["\(what) : \(ImageCatalogLogic.sizeText(done)) sur \(ImageCatalogLogic.sizeText(total))"]
        if let f = fraction { parts[0] += " (\(Int(f * 100)) %)" }
        if phase == .downloading, bytesPerSecond > 1 {
            parts.append("\(ImageCatalogLogic.sizeText(UInt64(bytesPerSecond)))/s")
            if let s = secondsRemaining { parts.append("reste \(ImageCatalogLogic.durationText(s))") }
        }
        return parts.joined(separator: " · ")
    }
}

/// Catalogue d'images cloud dans l'assistant « Nouvelle VM Linux » (étape 16b).
public enum ImageCatalogLogic {
    /// « 886 Mio », « 1,2 Gio » (virgule décimale, indépendant des réglages du Mac).
    public static func sizeText(_ bytes: UInt64) -> String {
        let mib = 1024.0 * 1024.0
        let b = Double(bytes)
        if b < 1024 * mib {
            return "\(Int((b / mib).rounded())) Mio"
        }
        let g = String(format: "%.1f", b / (1024 * mib)).replacingOccurrences(of: ".", with: ",")
        return "\(g) Gio"
    }

    /// « 45 s », « 1 min 3 s », « 1 h 5 min ».
    public static func durationText(_ seconds: Double) -> String {
        let s = max(0, Int(seconds.rounded()))
        if s < 60 { return "\(s) s" }
        if s < 3600 { return "\(s / 60) min \(s % 60) s" }
        return "\(s / 3600) h \((s % 3600) / 60) min"
    }

    /// Symbole SF générique par distribution (pas de logo de marque déposée).
    public static func symbol(forDistro id: String) -> String {
        switch id {
        case "ubuntu": "circle.hexagongrid"
        case "debian": "swirl.circle.righthalf.filled"
        case "fedora": "f.cursive.circle"
        case "kali": "lock.shield"
        default: "terminal"
        }
    }

    /// État du cache en une ligne.
    public static func statusLine(_ image: CatalogImage) -> String {
        switch image.state {
        case .cached:
            return "Dans le cache · \(sizeText(image.sizeBytes))"
        case .partial:
            return "Téléchargement interrompu (\(sizeText(image.cachedBytes)) sur \(sizeText(image.sizeBytes))) : reprise possible"
        case .wrongSize:
            return "Fichier du cache inutilisable (taille inattendue) : à supprimer"
        case .absent:
            return "À télécharger · \(sizeText(image.sizeBytes))"
        }
    }

    /// Le fichier est à télécharger (ou à reprendre) avant la création.
    public static func needsDownload(_ image: CatalogImage) -> Bool {
        image.state == .absent || image.state == .partial
    }

    /// Une image au fichier de taille inattendue ne se télécharge plus : il faut d'abord la retirer.
    public static func needsRemoval(_ image: CatalogImage) -> Bool {
        image.state == .wrongSize
    }

    /// Tailles de disque proposées : au moins le minimum de l'image (Kali : 25 Gio).
    public static func diskChoices(for image: CatalogImage?) -> [Int] {
        let base = [16, 32, 64, 128, 256]
        guard let image else { return base.filter { $0 >= 32 } }
        let minimum = Int(image.minDiskGib)
        return base.filter { $0 >= minimum }
    }

    /// Taille de disque à sélectionner : celle demandée si elle convient, sinon la plus petite.
    public static func clampedDisk(_ wanted: Int, for image: CatalogImage?) -> Int {
        let choices = diskChoices(for: image)
        if choices.contains(wanted) { return wanted }
        return choices.first(where: { $0 >= wanted }) ?? choices.last ?? wanted
    }

    /// Compte refusé parce que l'image le crée elle-même (`ubuntu`, `kali`…).
    public static func accountProblem(user: String, image: CatalogImage?) -> String? {
        guard let image, !image.defaultUser.isEmpty, user == image.defaultUser else { return nil }
        return "« \(user) » est le compte que l'image \(image.name) crée elle-même : choisissez un autre nom."
    }

    /// Mentions à afficher sous l'image choisie.
    public static func notes(for image: CatalogImage) -> [String] {
        var out: [String] = []
        if !image.secureBoot { out.append("Secure Boot sera désactivé pour cette image (chargeur non signé).") }
        if image.archive { out.append("Archive compressée : l'image est extraite à la création.") }
        if image.rolling {
            out.append("Adresse « latest » : si le fichier a été renouvelé, la somme épinglée ne correspondra plus et Ferrovisor devra être mis à jour.")
        }
        out.append("Groupe administrateur : \(image.adminGroup).")
        return out
    }

    /// Image du catalogue de cette distribution (la première, donc la plus récente).
    public static func image(forDistro id: String, in list: [CatalogImage]) -> CatalogImage? {
        list.first { $0.distro == id }
    }

    /// Image par identifiant.
    public static func image(id: String?, in list: [CatalogImage]) -> CatalogImage? {
        guard let id else { return nil }
        return list.first { $0.id == id }
    }
}
