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
    }
}

/// Menu « Machine » : agit sur la VM de la fenêtre Écran active.
struct MachineCommands: Commands {
    let model: AppModel
    @FocusedValue(\.vmName) private var vmName
    @Environment(\.openWindow) private var openWindow

    /// VM visée par les commandes d'instantané : celle de l'écran actif, sinon la sélection.
    private var targetVM: String? { vmName ?? model.selection }

    private var canSnapshot: Bool {
        guard let n = targetVM, let vm = model.vms.first(where: { $0.name == n }) else { return false }
        return (vm.state == .running || vm.state == .stopped) && model.pending[n] == nil
    }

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

    private var target: String? { vmName ?? model.selection }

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

    /// VM visée : celle de l'écran actif ; en Cohérence la fenêtre Écran est cachée et ne porte plus
    /// le focus, on retombe alors sur la VM en Cohérence, puis sur la sélection.
    private var target: String? { vmName ?? model.coherence.activeVM ?? model.selection }

    private var reason: String? { model.coherence.unavailableReason(for: target) }

    var body: some Commands {
        // Dans le menu Présentation du système (pas de second menu du même nom).
        CommandGroup(after: .toolbar) {
            Divider()
            if model.coherence.isActive {
                Button("Quitter la Cohérence") { model.coherence.exit(nil) }
                    .keyboardShortcut("c", modifiers: [.control, .command])
            } else {
                Button(reason.map { "Cohérence (indisponible : \($0))" } ?? "Cohérence") {
                    if let n = target { model.coherence.enter(n) }
                }
                .keyboardShortcut("c", modifiers: [.control, .command])
                .disabled(reason != nil)
            }
        }
    }
}

extension Color {
    /// Teinte « rouille » propre à Ferrovisor.
    static let rust = Color(red: 0.76, green: 0.31, blue: 0.14)
}
