import AppKit
import FerrovisorKit
import SwiftUI

/// Nouvelle version : une question par jour à GitHub, au plus, sans donnée du Mac. L'image disque
/// n'est téléchargée qu'à la demande et l'app n'installe rien : elle ouvre l'image vérifiée.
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
    /// Feuille des nouveautés.
    var showing = false
    private(set) var progress: DownloadProgress?
    private(set) var downloadError: String?
    @ObservationIgnored private var cancelToken: CancelToken?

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
                if asked { showing = true }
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

    /// Télécharge, vérifie puis ouvre l'image disque dans le Finder.
    func download(_ service: VmService) async {
        guard let release = available, progress == nil else { return }
        let token = CancelToken()
        cancelToken = token
        downloadError = nil
        progress = DownloadProgress(phase: .connecting, done: 0, total: release.dmgSize ?? 0)
        defer {
            progress = nil
            cancelToken = nil
        }
        do {
            let url = try await service.fetchUpdate(release, cancel: token) { p in
                Task { @MainActor in if self.progress != nil { self.progress = p } }
            }
            NSWorkspace.shared.open(url)
        } catch FvError.Cancelled {
        } catch {
            downloadError = message(for: error)
        }
    }

    func cancelDownload() { cancelToken?.cancel() }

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
            Button("Nouveautés et téléchargement…") { updates.showing = true }
            Button("Ignorer") { updates.dismiss() }
        }
        .padding(10)
        .background(.tint.opacity(0.12))
    }
}

/// Nouveautés d'une version, téléchargement et marche à suivre.
struct UpdateSheet: View {
    let release: NewRelease
    let model: AppModel
    private var updates: UpdateCheck { model.updates }

    /// Markdown simple : gras, liens, code.
    private var notes: AttributedString {
        let text = ReleaseNotes.text(release.notes)
        let options = AttributedString.MarkdownParsingOptions(
            interpretedSyntax: .inlineOnlyPreservingWhitespace)
        return (try? AttributedString(markdown: text, options: options)) ?? AttributedString(text)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Ferrovisor \(release.version)").font(.title2.bold())
            ScrollView {
                Text(notes).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(height: 260)
            .padding(10)
            .background(.quaternary.opacity(0.4), in: .rect(cornerRadius: 8))
            if let p = updates.progress {
                ProgressView(value: p.fraction)
                Text(p.line).font(.callout).foregroundStyle(.secondary)
            } else {
                Text("Une fois l'image ouverte : éteignez vos VM, quittez Ferrovisor, puis glissez la nouvelle version dans Applications. Vos VM ne changent pas.")
                    .font(.callout).foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if let error = updates.downloadError {
                Text(error).foregroundStyle(.red).textSelection(.enabled)
                    .fixedSize(horizontal: false, vertical: true)
            }
            HStack {
                Button("Voir sur GitHub") { updates.openPage() }
                Spacer()
                if updates.progress != nil {
                    Button("Annuler") { updates.cancelDownload() }
                } else {
                    Button("Plus tard", role: .cancel) { updates.showing = false }
                        .keyboardShortcut(.cancelAction)
                    if release.dmgSize != nil {
                        Button("Télécharger et ouvrir") { Task { await updates.download(model.service) } }
                            .keyboardShortcut(.defaultAction)
                    }
                }
            }
        }
        .padding(20)
        .frame(width: 520)
        .interactiveDismissDisabled(updates.progress != nil)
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
