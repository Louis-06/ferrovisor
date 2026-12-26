import FerrovisorKit
import SwiftUI

@main
struct FerrovisorApp: App {
    // Pas de @State : le plugin de macros SwiftUI (SwiftUIMacros) est absent des Command Line Tools.
    private let model = AppModel()
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate

    init() {
        AppDelegate.model = model
        // Pas d'onglets : ils ajoutaient aux menus six commandes sans usage ici.
        NSWindow.allowsAutomaticWindowTabbing = false
        // Langue retenue par macOS pour cette app : les textes venus de Rust la suivent.
        setDisplayEnglish(on: Bundle.main.preferredLocalizations.first != "fr")
    }

    var body: some Scene {
        WindowGroup("Ferrovisor", id: "main") {
            ContentView()
                .environment(model)
                .frame(minWidth: 760, minHeight: 480)
        }
        .commands {
            AppCommands(model: model)
            PresentationCommands(model: model)
            MachineCommands(model: model)
        }

        MenuBarExtra(
            "Ferrovisor", systemImage: "desktopcomputer",
            isInserted: Binding(get: { model.menuBar.visible }, set: { model.menuBar.visible = $0 })
        ) {
            MenuBarContent(model: model)
        }

        WindowGroup("Écran", id: "display", for: String.self) { name in
            if let vm = name.wrappedValue {
                DisplayWindow(name: vm).environment(model)
            }
        }
        .defaultSize(width: 1024, height: 768)

        WindowGroup("Écran", id: "extra-screen", for: ExtraScreen.self) { target in
            if let target = target.wrappedValue {
                ExtraScreenWindow(target: target).environment(model)
            }
        }
        .defaultSize(width: 1024, height: 768)
        .commandsRemoved()

        WindowGroup("Instantanés", id: "snapshots", for: String.self) { name in
            if let vm = name.wrappedValue {
                SnapshotsWindow(name: vm).environment(model)
            }
        }
        .defaultSize(width: 680, height: 460)

        WindowGroup("Capture", id: "capture", for: CaptureWindowTarget.self) { target in
            if let t = target.wrappedValue {
                CaptureWindow(target: t).environment(model)
            }
        }
        .defaultSize(width: 1100, height: 700)

        // `Window` et non `WindowGroup` : une seule fenêtre, ramenée devant si elle est déjà ouverte.
        // Leurs commandes sont dans le menu Fenêtre (voir `AppCommands`).
        Window("Réseaux", id: "networks") {
            NetworksWindow().environment(model)
        }
        .defaultSize(width: 820, height: 520)
        .commandsRemoved()

        Window("Topologie du réseau", id: "topology") {
            TopologyWindow().environment(model)
        }
        .defaultSize(width: 1180, height: 700)
        .commandsRemoved()

        Settings { SettingsView(menuBar: model.menuBar, updates: model.updates) }
    }
}

extension Color {
    /// Teinte « rouille » propre à Ferrovisor.
    static let rust = Color(red: 0.76, green: 0.31, blue: 0.14)
}
