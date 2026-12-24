import AppKit
import FerrovisorKit

/// Alerte d'erreur de l'app : en feuille sur la fenêtre que l'utilisateur regarde, quelle qu'elle
/// soit (au-dessus d'une feuille déjà ouverte), modale s'il n'y en a aucune.
@MainActor
final class ErrorAlert {
    private var queue = AlertQueue()

    func show(_ message: String) {
        if let next = queue.push(message) { present(next) }
    }

    private func present(_ text: String) {
        // Par la boucle d'événements : une alerte modale lancée depuis une tâche du fil principal
        // bloquerait toutes les autres.
        RunLoop.main.perform(inModes: [.common]) {
            MainActor.assumeIsolated { self.run(text) }
        }
    }

    private func run(_ text: String) {
        let alert = NSAlert()
        alert.messageText = String(localized: "Erreur")
        alert.informativeText = text
        alert.addButton(withTitle: String(localized: "OK"))
        guard let window = Self.targetWindow() else {
            NSApp.activate(ignoringOtherApps: true)
            alert.runModal()
            next()
            return
        }
        // Fenêtre fermée sous l'alerte : la feuille doit se terminer, sinon la file reste bloquée.
        let closing = NotificationCenter.default.addObserver(
            forName: NSWindow.willCloseNotification, object: window, queue: .main
        ) { [weak window] _ in
            MainActor.assumeIsolated { window?.endSheet(alert.window) }
        }
        alert.beginSheetModal(for: window) { _ in
            NotificationCenter.default.removeObserver(closing)
            self.next()
        }
    }

    private func next() {
        if let text = queue.dismissed() { present(text) }
    }

    private static func targetWindow() -> NSWindow? {
        func usable(_ w: NSWindow) -> Bool {
            w.isVisible && w.styleMask.contains(.titled) && !(w is NSPanel)
        }
        let first = [NSApp.keyWindow, NSApp.mainWindow].compactMap { $0 }.first(where: usable)
        guard var window = first ?? NSApp.orderedWindows.first(where: usable) else { return nil }
        while let sheet = window.attachedSheet { window = sheet }
        return window
    }
}
