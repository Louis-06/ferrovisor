import AppKit
import FerrovisorKit
import SwiftUI

/// Avis de nouvelle version : une question par jour à GitHub, au plus, sans donnée du Mac. L'app
/// ne télécharge et n'installe rien : elle ouvre la page de publication.
@Observable @MainActor
final class UpdateCheck {
    enum Outcome: Equatable {
        case upToDate
        case failed(String)
    }

    private(set) var available: NewRelease?
    private(set) var checking = false
    /// Résultat d'une recherche demandée au menu (alerte).
    var outcome: Outcome?

    @ObservationIgnored private let defaults = UserDefaults.standard
    private static let automaticKey = "updateCheckAutomatic"
    private static let lastKey = "updateCheckLast"
    private static let skippedKey = "updateCheckSkipped"

    var automatic: Bool {
        didSet { defaults.set(automatic, forKey: Self.automaticKey) }
    }

    init() {
        automatic = UserDefaults.standard.object(forKey: Self.automaticKey) as? Bool ?? true
    }

    /// Recherche quotidienne : silencieuse en cas d'échec ou de version à jour.
    func checkIfDue() async {
        let last = defaults.object(forKey: Self.lastKey) as? Date ?? .distantPast
        let age = Date.now.timeIntervalSince(last)
        guard automatic, age > 24 * 3600 || age < 0 else { return }
        defaults.set(Date.now, forKey: Self.lastKey)
        await check(asked: false)
    }

    func check(asked: Bool) async {
        guard !checking else { return }
        checking = true
        defer { checking = false }
        do {
            let found = try await Task.detached { try checkNewRelease() }.value
            guard let found else {
                available = nil
                if asked { outcome = .upToDate }
                return
            }
            if asked || defaults.string(forKey: Self.skippedKey) != found.version {
                available = found
            }
        } catch {
            if asked { outcome = .failed(message(for: error)) }
        }
    }

    /// Ne plus signaler cette version (la suivante le sera).
    func dismiss() {
        defaults.set(available?.version, forKey: Self.skippedKey)
        available = nil
    }

    func openPage() {
        if let url = available.flatMap({ URL(string: $0.url) }) { NSWorkspace.shared.open(url) }
    }
}

struct UpdateBanner: View {
    let release: NewRelease
    let updates: UpdateCheck

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: "arrow.down.circle.fill").foregroundStyle(.tint)
            Text("Ferrovisor \(release.version) est disponible.").fontWeight(.medium)
            Spacer()
            Button("Voir la nouvelle version") { updates.openPage() }
            Button("Ignorer") { updates.dismiss() }
        }
        .padding(10)
        .background(.tint.opacity(0.12))
    }
}

struct UpdateCommands: Commands {
    @Bindable var updates: UpdateCheck

    var body: some Commands {
        CommandGroup(after: .appInfo) {
            Button("Rechercher une nouvelle version…") { Task { await updates.check(asked: true) } }
                .disabled(updates.checking)
            Toggle("Vérifier chaque jour", isOn: $updates.automatic)
        }
    }
}
