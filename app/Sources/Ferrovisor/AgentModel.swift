import AppKit
import FerrovisorKit
import Observation

/// Lien avec l'agent d'une VM en marche et synchronisation du presse-papiers (thread principal).
@MainActor @Observable
final class AgentModel {
    let name: String
    /// Identité de l'agent s'il est connecté.
    var info: AgentInfo?
    var errorMessage: String?

    @ObservationIgnored private var client: AgentClient?
    @ObservationIgnored private var poller: Task<Void, Never>?
    @ObservationIgnored private var sync: ClipboardSyncState
    @ObservationIgnored private var clipboardEnabled: Bool

    init(name: String, clipboardEnabled: Bool) {
        self.name = name
        self.clipboardEnabled = clipboardEnabled
        sync = ClipboardSyncState(initialChangeCount: NSPasteboard.general.changeCount)
        open()
    }

    var isConnected: Bool { info != nil }

    var statusText: String {
        guard let i = info else { return "non connecté" }
        return "connecté (version \(i.agentVersion), Windows \(i.osVersion))"
    }

    func setClipboardEnabled(_ enabled: Bool) {
        clipboardEnabled = enabled
    }

    private func open() {
        do {
            client = try AgentClient(
                vmName: name,
                onConnected: { [weak self] i in
                    Task { @MainActor in self?.info = i }
                },
                onClipboard: { [weak self] text in
                    Task { @MainActor in self?.receive(text) }
                },
                onDisconnected: { [weak self] in
                    Task { @MainActor in self?.info = nil }
                })
        } catch {
            errorMessage = message(for: error)
            return
        }
        poller = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(for: .milliseconds(500))
                self?.pollPasteboard()
            }
        }
    }

    /// Mac → Windows : envoie le texte copié sur le Mac s'il ne vient pas de Windows.
    private func pollPasteboard() {
        let pb = NSPasteboard.general
        let text = sync.localChange(changeCount: pb.changeCount, text: pb.string(forType: .string))
        guard let text, clipboardEnabled, isConnected else { return }
        try? client?.setClipboard(text)
    }

    /// Windows → Mac : écrit dans le presse-papiers et mémorise le compteur résultant.
    private func receive(_ text: String) {
        guard clipboardEnabled else { return }
        let pb = NSPasteboard.general
        if pb.string(forType: .string) == text { return }
        pb.clearContents()
        pb.setString(text, forType: .string)
        sync.recordOwnWrite(changeCount: pb.changeCount)
    }

    /// Arrêt ou redémarrage de Windows par l'agent ; `false` si l'agent n'est pas joignable.
    @discardableResult
    func shutdown(reboot: Bool) -> Bool {
        guard isConnected, let client else { return false }
        do {
            try client.shutdown(reboot: reboot)
            return true
        } catch {
            errorMessage = message(for: error)
            return false
        }
    }

    func close() {
        poller?.cancel()
        poller = nil
        client?.close()
        client = nil
        info = nil
    }
}
