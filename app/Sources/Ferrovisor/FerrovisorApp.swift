import SwiftUI

@main
struct FerrovisorApp: App {
    // Pas de @State : le plugin de macros SwiftUI (SwiftUIMacros) est absent des Command Line Tools.
    private let model = AppModel()

    var body: some Scene {
        WindowGroup("Ferrovisor") {
            ContentView()
                .environment(model)
                .frame(minWidth: 760, minHeight: 480)
        }
        .commands {
            CommandGroup(replacing: .newItem) {
                Button("Nouvelle machine virtuelle…") { model.openNewVM() }
                    .keyboardShortcut("n")
            }
            MachineCommands(model: model)
        }

        WindowGroup("Écran", id: "display", for: String.self) { name in
            if let vm = name.wrappedValue {
                DisplayWindow(name: vm).environment(model)
            }
        }
        .defaultSize(width: 1024, height: 768)
    }
}

/// Menu « Machine » : agit sur la VM de la fenêtre Écran active.
struct MachineCommands: Commands {
    let model: AppModel
    @FocusedValue(\.vmName) private var vmName

    private var running: Bool {
        vmName.flatMap { n in model.vms.first { $0.name == n } }?.state == .running
    }

    private var agentConnected: Bool {
        vmName.flatMap { model.agents[$0] }?.isConnected ?? false
    }

    var body: some Commands {
        CommandMenu("Machine") {
            Button("Arrêter Windows") {
                if let n = vmName { Task { await model.shutdownWindows(n) } }
            }
            .disabled(!running)
            Button("Redémarrer Windows") {
                if let n = vmName { model.rebootWindows(n) }
            }
            .disabled(!running || !agentConnected)
        }
    }
}

extension Color {
    /// Teinte « rouille » propre à Ferrovisor.
    static let rust = Color(red: 0.76, green: 0.31, blue: 0.14)
}
