import Testing

@testable import FerrovisorKit

/// `DownloadProgress` ne fait que passer ses valeurs au cœur Rust : les textes et les calculs sont
/// testés dans `fv_core::logic::catalog` (étape 19h). Ici, seulement le branchement.
@Suite struct DownloadProgressTests {
    @Test func progressionDuTelechargement() {
        let p = DownloadProgress(
            phase: .downloading, done: 120 * 1_048_576, total: 886 * 1_048_576,
            bytesPerSecond: 12 * 1_048_576, source: "cloud-images.ubuntu.com")
        #expect(abs((p.fraction ?? 0) - 120.0 / 886.0) < 1e-9)
        #expect(p.line == "Téléchargement : 120 Mio sur 886 Mio (13 %) · 12 Mio/s · reste 1 min 4 s")
        #expect(abs((p.secondsRemaining ?? 0) - 766.0 / 12.0) < 1e-6)
        #expect(DownloadProgress(phase: .connecting, done: 0, total: 0).line == "Connexion au serveur…")
        #expect(DownloadProgress(phase: .extracting, done: 0, total: 0).fraction == nil)
    }
}
