import AppKit
import FerrovisorKit
import SwiftUI

extension View {
    /// Tient `gate` au courant de la visibilité de la fenêtre de cette vue (réduite, cachée,
    /// recouverte ou sur un autre bureau : non visible).
    func windowVisibility(_ gate: VisibilityGate) -> some View {
        background(WindowVisibilityReader(gate: gate))
    }
}

private struct WindowVisibilityReader: NSViewRepresentable {
    let gate: VisibilityGate

    func makeNSView(context: Context) -> Reader {
        let view = Reader()
        view.gate = gate
        return view
    }

    func updateNSView(_ nsView: Reader, context: Context) {}

    @MainActor
    final class Reader: NSView {
        var gate: VisibilityGate?
        private var token: NSObjectProtocol?

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            if let token { NotificationCenter.default.removeObserver(token) }
            token = nil
            guard let window else { return }
            gate?.set(window.occlusionState.contains(.visible))
            token = NotificationCenter.default.addObserver(
                forName: NSWindow.didChangeOcclusionStateNotification, object: window, queue: .main
            ) { [weak self] _ in
                MainActor.assumeIsolated {
                    guard let self, let window = self.window else { return }
                    self.gate?.set(window.occlusionState.contains(.visible))
                }
            }
        }
    }
}
