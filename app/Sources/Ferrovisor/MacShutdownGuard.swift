import AppKit
import FerrovisorKit
import SwiftUI

/// Retient l'extinction (ou le redémarrage) du Mac le temps d'éteindre proprement les VM.
@MainActor
final class MacShutdownGuard {
    private var panel: NSPanel?
    private var work: Task<Void, Never>?

    /// Réponse à `applicationShouldTerminate` ; la vraie réponse suit par `reply(toApplicationShouldTerminate:)`.
    func hold(_ model: AppModel) -> NSApplication.TerminateReply {
        guard work == nil else { return .terminateLater }
        work = Task {
            // Liste relue : `fvctl` a pu démarrer une VM depuis le dernier passage.
            let vms = (try? await model.service.list()) ?? model.vms
            let machines = MacShutdown.toStop(vms)
            if machines.isEmpty { return finish(true) }
            showPanel(machines.map(\.name))
            model.coherence.exit(nil)
            let failed = await model.stopForMacShutdown(machines)
            if Task.isCancelled { return }
            panel?.orderOut(nil)
            if failed.isEmpty { finish(true) } else { ask(failed) }
        }
        return .terminateLater
    }

    private func finish(_ quit: Bool) {
        panel?.close()
        panel = nil
        work = nil
        NSApp.reply(toApplicationShouldTerminate: quit)
    }

    private func cancel() {
        guard let work else { return }
        work.cancel()
        finish(false)
    }

    private func ask(_ failed: [String]) {
        // Par la boucle d'événements : une alerte modale lancée depuis une tâche bloquerait les autres.
        RunLoop.main.perform(inModes: [.common]) {
            MainActor.assumeIsolated {
                let alert = NSAlert()
                alert.alertStyle = .critical
                alert.messageText = String(localized: "Des machines virtuelles sont encore en marche")
                alert.informativeText =
                    failed.joined(separator: "\n\n") + "\n\n"
                    + String(
                        localized: "Éteindre le Mac maintenant revient pour elles à une coupure de courant : le travail non enregistré serait perdu.")
                alert.addButton(withTitle: String(localized: "Ne pas éteindre le Mac"))
                alert.addButton(withTitle: String(localized: "Éteindre quand même")).hasDestructiveAction = true
                NSApp.activate(ignoringOtherApps: true)
                self.finish(alert.runModal() == .alertSecondButtonReturn)
            }
        }
    }

    private func showPanel(_ names: [String]) {
        let p = NSPanel(
            contentRect: .zero, styleMask: [.titled, .fullSizeContentView], backing: .buffered, defer: false)
        p.titleVisibility = .hidden
        p.titlebarAppearsTransparent = true
        p.isReleasedWhenClosed = false
        p.level = .modalPanel
        p.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        p.contentViewController = NSHostingController(
            rootView: ShutdownPanel(names: names) { [weak self] in self?.cancel() })
        p.center()
        panel = p
        NSApp.activate(ignoringOtherApps: true)
        p.makeKeyAndOrderFront(nil)
    }
}

private struct ShutdownPanel: View {
    let names: [String]
    let cancel: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 12) {
            HStack(spacing: 10) {
                ProgressView().controlSize(.small)
                Text("Extinction des machines virtuelles avant celle du Mac…").font(.headline)
            }
            Text(names.joined(separator: ", ")).lineLimit(3)
            Text("Le Mac s'éteindra ensuite tout seul. Cela peut prendre une minute.")
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            HStack {
                Spacer()
                Button("Ne pas éteindre le Mac", action: cancel).keyboardShortcut(.cancelAction)
            }
        }
        .padding(20)
        .frame(width: 420)
    }
}
