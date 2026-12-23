import FerrovisorKit
import SwiftUI

@main
struct FerrovisorApp: App {
    // Pas de @State : le plugin de macros SwiftUI (SwiftUIMacros) est absent des Command Line Tools.
    private let model = AppModel()
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate

    init() {
        AppDelegate.model = model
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
            CommandGroup(replacing: .newItem) {
                Button("Nouvelle machine virtuelle…") { model.openNewVM() }
                    .keyboardShortcut("n")
            }
            CommandGroup(after: .appInfo) {
                Button("Licences des composants…") {
                    if let dir = Bundle.main.resourceURL?.appendingPathComponent("Licenses") {
                        NSWorkspace.shared.open(dir)
                    }
                }
            }
            UpdateCommands(updates: model.updates)
            CommandGroup(replacing: .help) {
                Button("Exporter un diagnostic…") { Task { await model.exportDiagnostic() } }
                Button("Signaler un problème…") {
                    if let url = URL(string: "https://github.com/Louis-06/ferrovisor/issues/new/choose") {
                        NSWorkspace.shared.open(url)
                    }
                }
            }
            CommandGroup(after: .appInfo) {
                Toggle(
                    "Icône dans la barre des menus",
                    isOn: Binding(get: { model.menuBar.visible }, set: { model.menuBar.visible = $0 }))
            }
            MachineCommands(model: model)
            PresentationCommands(model: model)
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

        WindowGroup("Réseaux", id: "networks") {
            NetworksWindow().environment(model)
        }
        .defaultSize(width: 820, height: 520)

        WindowGroup("Topologie du réseau", id: "topology") {
            TopologyWindow().environment(model)
        }
        .defaultSize(width: 1180, height: 700)
    }
}

/// Menu « Machine » : agit sur la VM de la fenêtre Écran active.
struct MachineCommands: Commands {
    let model: AppModel
    @FocusedValue(\.vmName) private var vmName
    @Environment(\.openWindow) private var openWindow

    /// VM de l'écran actif : valeur focalisée, sinon la fenêtre Écran clé (le clavier rendu au Mac
    /// retire la valeur focalisée sans changer de fenêtre ; voir `MenuTarget`).
    private var screenVM: String? { vmName ?? model.keyDisplayVM }

    /// VM visée par les commandes d'instantané : celle de l'écran actif, sinon la sélection.
    private var targetVM: String? { screenVM ?? model.selection }

    private var canSnapshot: Bool {
        guard let n = targetVM, let vm = model.vms.first(where: { $0.name == n }) else { return false }
        return (vm.state == .running || vm.state == .stopped) && !vm.suspended && model.pending[n] == nil
    }

    private var running: Bool {
        screenVM.flatMap { n in model.vms.first { $0.name == n } }?.state == .running
    }

    private var agentConnected: Bool {
        screenVM.flatMap { model.agents[$0] }?.isConnected ?? false
    }

    var body: some Commands {
        CommandMenu("Machine") {
            if let n = targetVM, let vm = model.vms.first(where: { $0.name == n }) {
                PowerMenu(vm: vm, model: model, offersStop: false)
                Divider()
            }
            Button("Arrêter la VM") {
                if let n = model.menuTarget(focused: vmName) { Task { await model.shutdownWindows(n) } }
            }
            .disabled(!running)
            Button("Redémarrer la VM") {
                if let n = model.menuTarget(focused: vmName) { model.rebootWindows(n) }
            }
            .disabled(!running || !agentConnected)
            Divider()
            Button("Prendre un instantané…") {
                if let n = targetVM {
                    model.snapshotUI.startTake(n)
                    openWindow(id: "snapshots", value: n)
                }
            }
            .keyboardShortcut("s", modifiers: [.option, .command])
            .disabled(!canSnapshot)
            Button("Instantanés…") {
                if let n = targetVM { openWindow(id: "snapshots", value: n) }
            }
            .disabled(targetVM == nil)
            Divider()
            Button("Réseaux…") { openWindow(id: "networks") }
            Button("Topologie du réseau…") { openWindow(id: "topology") }
                .keyboardShortcut("t", modifiers: [.option, .command])
        }
    }
}

/// Menu « Présentation » : mode Cohérence (⌃⌘C).
struct PresentationCommands: Commands {
    let model: AppModel
    @FocusedValue(\.vmName) private var vmName

    /// VM visée pour le titre du menu (voir `MenuTarget` : le clavier rendu au Mac retire la valeur
    /// focalisée ; la fenêtre Écran clé, elle, reste connue du modèle).
    private var target: String? {
        MenuTarget.resolve(
            focused: vmName, keyDisplay: model.keyDisplayVM, coherenceActive: model.coherence.activeVM,
            selection: model.selection)
    }

    private var reason: String? { model.coherence.unavailableReason(for: target) }

    var body: some Commands {
        // Dans le menu Présentation du système (pas de second menu du même nom).
        CommandGroup(after: .toolbar) {
            Divider()
            if model.coherence.isActive {
                Button("Quitter la Cohérence") { model.coherence.exit(nil) }
                    .keyboardShortcut("c", modifiers: [.control, .command])
            } else {
                // Jamais désactivé : un élément grisé sur une valeur périmée ne laissait aucune
                // trace ; le clic dit maintenant toujours pourquoi la Cohérence est impossible
                // (alerte dans la fenêtre Écran). La VM est recalculée au moment du clic.
                Button(reason.map { "Cohérence (indisponible : \($0))" } ?? "Cohérence") {
                    model.coherence.enterFromMenu(model.menuTarget(focused: vmName))
                }
                .keyboardShortcut("c", modifiers: [.control, .command])
            }
        }
    }
}

extension Color {
    /// Teinte « rouille » propre à Ferrovisor.
    static let rust = Color(red: 0.76, green: 0.31, blue: 0.14)
}
