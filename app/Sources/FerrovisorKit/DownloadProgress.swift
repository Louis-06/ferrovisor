import Foundation

/// Avancement d'un téléchargement d'image, reçu du cœur Rust (étape 16b) : valeurs brutes. Le texte,
/// la fraction et le temps restant viennent du cœur (`fv_core::logic::catalog`, étape 19h).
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
    public var fraction: Double? { imageProgressFraction(done: done, total: total) }

    /// Temps restant estimé, en secondes (téléchargement seulement, débit connu).
    public var secondsRemaining: Double? {
        imageSecondsRemaining(phase: phase, done: done, total: total, bytesPerSecond: bytesPerSecond)
    }

    /// Ligne affichée sous la barre : « Téléchargement : 120 Mio sur 886 Mio (14 %) · 12,0 Mio/s ·
    /// reste 1 min 3 s ».
    public var line: String {
        imageProgressLine(phase: phase, done: done, total: total, bytesPerSecond: bytesPerSecond)
    }
}
