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
        }

        WindowGroup("Écran", id: "display", for: String.self) { name in
            if let vm = name.wrappedValue {
                DisplayWindow(name: vm).environment(model)
            }
        }
        .defaultSize(width: 1024, height: 768)
    }
}

extension Color {
    /// Teinte « rouille » propre à Ferrovisor.
    static let rust = Color(red: 0.76, green: 0.31, blue: 0.14)
}
