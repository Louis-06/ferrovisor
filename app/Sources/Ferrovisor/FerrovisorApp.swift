import FerrovisorKit
import SwiftUI

@main
struct FerrovisorApp: App {
    // Pas de @State : le plugin de macros SwiftUI (SwiftUIMacros) est absent des Command Line Tools.
    private let model = AppModel()
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var appDelegate

    init() {
        AppDelegate.model = model
    }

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
            UsbCommands(model: model)
            PresentationCommands(model: model)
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
        return (vm.state == .running || vm.state == .stopped) && model.pending[n] == nil
    }

    private var running: Bool {
        screenVM.flatMap { n in model.vms.first { $0.name == n } }?.state == .running
    }

    private var agentConnected: Bool {
        screenVM.flatMap { model.agents[$0] }?.isConnected ?? false
    }

    var body: some Commands {
        CommandMenu("Machine") {
            Button("Arrêter Windows") {
                if let n = model.menuTarget(focused: vmName) { Task { await model.shutdownWindows(n) } }
            }
            .disabled(!running)
            Button("Redémarrer Windows") {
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

/// Contenu du sous-menu « USB » : une case par appareil du Mac, cochée s'il est connecté à la VM.
struct UsbMenuContent: View {
    let model: AppModel
    let vm: String?

    private var running: Bool {
        vm.flatMap { n in model.vms.first { $0.name == n } }?.state == .running
    }

    var body: some View {
        let devices = model.usb.list(for: vm)
        if devices.isEmpty {
            Text("Aucun appareil USB branché sur le Mac")
        }
        ForEach(devices, id: \.location) { d in
            Toggle(
                UsbLogic.menuTitle(d),
                isOn: Binding(
                    get: { d.attached },
                    set: { on in
                        if let vm { Task { await model.usb.setConnected(on, device: d, vm: vm) } }
                    })
            )
            .disabled(vm == nil || UsbLogic.disabledReason(d, running: running) != nil)
            .help(UsbLogic.disabledReason(d, running: running) ?? "Connecter à Windows")
        }
        if vm != nil, running, !devices.isEmpty {
            Divider()
            Menu("Toujours connecter à cette VM") {
                ForEach(devices.filter { $0.verdict == .ok || $0.rule }, id: \.location) { d in
                    Toggle(
                        UsbLogic.menuTitle(d),
                        isOn: Binding(
                            get: { d.rule },
                            set: { on in
                                if let vm { Task { await model.usb.setAlways(on, device: d, vm: vm) } }
                            }))
                }
            }
        }
        Divider()
        // Assistant USB privilégié (phase 9b) : appareils avec pilote macOS (clé USB, audio…).
        Text(UsbLogic.helperStatusLine(model.usb.helper))
        if let title = UsbLogic.helperInstallTitle(model.usb.helper) {
            Button(title) { Task { await model.usb.installHelper() } }
        }
        if let vm {
            Toggle(
                "Capturer les appareils avec pilote macOS (assistant)",
                isOn: Binding(
                    get: { model.usb.redir[vm] ?? false },
                    set: { on in Task { await model.usb.setRedir(on, vm: vm) } })
            )
            .disabled(running)
            .help(
                running
                    ? "Arrêtez la VM pour changer ce réglage : elle redémarrera avec le QEMU usbredir."
                    : "La VM démarrera avec le QEMU usbredir ; l'assistant détache le pilote macOS.")
        }
        Button("Actualiser") { Task { await model.usb.refresh() } }
    }
}

/// Menu « Périphériques » : appareils USB du Mac pour la VM de l'écran actif (sinon la sélection).
struct UsbCommands: Commands {
    let model: AppModel
    @FocusedValue(\.vmName) private var vmName

    private var target: String? { vmName ?? model.keyDisplayVM ?? model.selection }

    var body: some Commands {
        CommandMenu("Périphériques") {
            Menu("USB") { UsbMenuContent(model: model, vm: target) }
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
