import FerrovisorKit
import Observation
import SwiftUI

/// État de la connexion à l'écran d'une VM (thread principal).
@MainActor @Observable
final class DisplayModel {
    enum Phase {
        case connecting
        case live(VMDisplay)
        case stopped
        case failed(String)
    }

    let name: String
    var phase: Phase = .connecting
    private var task: Task<Void, Never>?

    init(name: String) { self.name = name }

    /// Se connecte (avec quelques tentatives : le socket peut tarder juste après le démarrage),
    /// puis surveille l'arrêt de la VM. `onStopped` est appelé 2 s après l'arrêt.
    func run(onStopped: @escaping @MainActor () -> Void) async {
        guard case .connecting = phase else { return }
        let name = name
        var lastError = "Écran indisponible."
        for _ in 0..<20 {
            do {
                let d = try await Task.detached { try VMDisplay.open(name) }.value
                phase = .live(d)
                // Surveillance : la fin de la session = la VM s'est arrêtée.
                while !Task.isCancelled && !d.isClosed {
                    try? await Task.sleep(for: .milliseconds(300))
                }
                if Task.isCancelled { return }
                phase = .stopped
                try? await Task.sleep(for: .seconds(2))
                if !Task.isCancelled { onStopped() }
                return
            } catch {
                lastError = message(for: error)
                try? await Task.sleep(for: .milliseconds(300))
                if Task.isCancelled { return }
            }
        }
        phase = .failed(lastError)
    }

    func close() {
        if case .live(let d) = phase { d.close() }
        phase = .stopped
    }
}

/// Fenêtre « Écran » d'une VM.
struct DisplayWindow: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    let name: String

    var body: some View {
        let dm = model.displayModel(for: name)
        ZStack {
            Color.black
            switch dm.phase {
            case .connecting:
                VStack(spacing: 10) {
                    ProgressView().controlSize(.large)
                    Text("Connexion à l'écran…").foregroundStyle(.white.opacity(0.8))
                }
            case .live(let display):
                VMDisplayView(display: display, vmName: name)
                if display.isClosed { stoppedLabel }
            case .stopped:
                stoppedLabel
            case .failed(let reason):
                VStack(spacing: 8) {
                    Image(systemName: "exclamationmark.triangle").font(.largeTitle)
                    Text(reason).multilineTextAlignment(.center)
                }
                .foregroundStyle(.white.opacity(0.85))
                .padding(24)
            }
        }
        .frame(minWidth: 480, minHeight: 320)
        .navigationTitle(name)
        .task { await dm.run { dismiss() } }
        .onDisappear { model.closeDisplay(name) }
    }

    private var stoppedLabel: some View {
        Text("Machine virtuelle arrêtée")
            .font(.title2.weight(.semibold))
            .foregroundStyle(.white)
            .padding(.horizontal, 20).padding(.vertical, 12)
            .background(.black.opacity(0.7), in: RoundedRectangle(cornerRadius: 10))
    }
}
