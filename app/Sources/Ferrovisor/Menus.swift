import AppKit
import FerrovisorKit
import SwiftUI

// Menus de la barre en haut de l'écran. Chacun a un seul sujet : l'app et ses réglages, la VM visée,
// l'affichage, les fenêtres, l'aide. La VM visée est toujours nommée en tête du menu « Machine ».

/// Menus Ferrovisor, Fichier, Fenêtre et Aide.
struct AppCommands: Commands {
    let model: AppModel
    @Environment(\.openWindow) private var openWindow

    var body: some Commands {
        CommandGroup(after: .appInfo) {
            Button("Rechercher une nouvelle version…") {
                // Le résultat s'affiche dans la fenêtre principale.
                openWindow.showMain()
                Task { await model.updates.check(asked: true) }
            }
            .disabled(model.updates.checking)
        }
        CommandGroup(replacing: .newItem) {
            Button("Nouvelle machine virtuelle…") {
                openWindow.showMain()
                model.openNewVM()
            }
            .keyboardShortcut("n")
            Button("Importer une VM…") {
                openWindow.showMain()
                model.chooseImport()
            }
        }
        CommandGroup(before: .windowList) {
            Button("Machines virtuelles") { openWindow.showMain() }
            Button("Réseaux") { openWindow(id: "networks") }
            Button("Topologie du réseau") { openWindow(id: "topology") }
                .keyboardShortcut("t", modifiers: [.option, .command])
            Divider()
        }
        CommandGroup(replacing: .help) {
            Button("Documentation de Ferrovisor") { open("https://github.com/Louis-06/ferrovisor#readme") }
            Button("Nouveautés des versions") { open("https://github.com/Louis-06/ferrovisor/releases") }
            Divider()
            Button("Signaler un problème…") {
                open("https://github.com/Louis-06/ferrovisor/issues/new/choose")
            }
            Button("Exporter un diagnostic…") { Task { await model.exportDiagnostic() } }
            Divider()
            Button("Licences des composants") {
                if let dir = Bundle.main.resourceURL?.appendingPathComponent("Licenses") {
                    NSWorkspace.shared.open(dir)
                }
            }
        }
    }

    private func open(_ address: String) {
        if let url = URL(string: address) { NSWorkspace.shared.open(url) }
    }
}

/// Menu « Présentation » : mode Cohérence (⌃⌘C).
struct PresentationCommands: Commands {
    let model: AppModel
    @FocusedValue(\.vmName) private var vmName

    var body: some Commands {
        CommandGroup(replacing: .toolbar) {
            // Jamais grisé : quand la Cohérence est impossible, le clic dit pourquoi (alerte). La VM
            // est recalculée au moment du clic.
            if model.coherence.isActive {
                Button("Quitter la Cohérence") { model.coherence.exit(nil) }
                    .keyboardShortcut("c", modifiers: [.control, .command])
            } else {
                Button("Passer en Cohérence") {
                    model.coherence.enterFromMenu(model.menuTarget(focused: vmName))
                }
                .keyboardShortcut("c", modifiers: [.control, .command])
            }
        }
    }
}

/// Menu « Machine » : tout ce qui agit sur la VM de l'écran actif, sinon sur celle choisie dans la
/// liste. Son nom est écrit en tête. La cible est relue au moment du clic (voir `MenuTarget`).
struct MachineCommands: Commands {
    let model: AppModel
    @FocusedValue(\.vmName) private var vmName
    @Environment(\.openWindow) private var openWindow

    private var target: VmInfo? {
        let name = MenuTarget.resolve(
            focused: vmName, keyDisplay: model.keyDisplayVM, coherenceActive: model.coherence.activeVM,
            selection: model.selection)
        return model.vms.first { $0.name == name }
    }

    var body: some Commands {
        CommandMenu("Machine") {
            if let vm = target {
                // Des traits simples : les `Section` en ajoutaient en double, dont un tout en haut.
                Text(vm.name)
                power(vm)
                Divider()
                Button("Prendre un instantané…") {
                    on { model.snapshotUI.startTake($0); openWindow(id: "snapshots", value: $0) }
                }
                .keyboardShortcut("s", modifiers: [.option, .command])
                .disabled(!canSnapshot(vm))
                Button("Gérer les instantanés…") { on { openWindow(id: "snapshots", value: $0) } }
                Button(vm.cloneLabel) {
                    on { name in
                        openWindow.showMain()
                        model.cloneUI.start(source: name, existing: model.vms.map(\.name))
                    }
                }
                .disabled(!idle(vm) || vm.state != .stopped || vm.suspended)
                TemplateButton(vm: vm, model: model)
                ExportButton(vm: vm, model: model)
                Divider()
                Button("Modifier le matériel…") { on { inMain($0) { model.editingHardware = $0 } } }
                    .disabled(!idle(vm) || vm.state != .stopped || vm.suspended || !vm.engineNative)
                Button("Afficher dans le Finder") { on { model.revealInFinder($0) } }
                Divider()
                Button("Supprimer…", role: .destructive) { on { inMain($0) { model.deleting = $0 } } }
                    .disabled(!idle(vm) || vm.state != .stopped)
            } else {
                Text("Aucune machine virtuelle choisie")
            }
        }
    }

    @ViewBuilder private func power(_ vm: VmInfo) -> some View {
        if vm.state == .running {
            Button("Afficher l'écran") { on { openWindow(id: "display", value: $0) } }
            ForEach(ExtraScreen.all(of: vm), id: \.self) { extra in
                Button("Afficher l'écran \(extra.screen + 1)") {
                    openWindow(id: "extra-screen", value: extra)
                }
            }
        } else {
            Button(vm.startLabel) {
                on { name in
                    Task {
                        if await model.start(name) {
                            openWindow(id: "display", value: name)
                        } else {
                            openWindow.showMain()
                        }
                    }
                }
            }
            .disabled(vm.state != .stopped || !vm.engineNative || !idle(vm) || vm.template)
        }
        PowerMenu(vm: vm, model: model, offersStop: false)
        if vm.state == .running {
            Divider()
            Button("Redémarrer") { on { model.rebootWindows($0) } }
                .disabled(!idle(vm) || model.agents[vm.name]?.isConnected != true)
            Button("Éteindre proprement") { on { name in Task { await model.stop(name, force: false) } } }
                .disabled(!idle(vm))
        }
        if vm.state == .running || vm.state == .stopping {
            Button("Forcer l'arrêt…", role: .destructive) { on { inMain($0) { model.forcingStop = $0 } } }
        }
    }

    private func idle(_ vm: VmInfo) -> Bool { model.pending[vm.name] == nil }

    private func canSnapshot(_ vm: VmInfo) -> Bool {
        (vm.state == .running || vm.state == .stopped) && !vm.suspended && idle(vm)
    }

    private func on(_ action: (String) -> Void) {
        if let name = model.menuTarget(focused: vmName) { action(name) }
    }

    /// Confirmations et feuilles : elles s'ouvrent dans la fenêtre principale, sur la fiche de la VM.
    private func inMain(_ name: String, _ action: (String) -> Void) {
        openWindow.showMain()
        model.selection = name
        action(name)
    }
}

/// Fenêtre « Réglages » (⌘,).
struct SettingsView: View {
    @Bindable var menuBar: MenuBarSettings
    @Bindable var updates: UpdateCheck

    var body: some View {
        Form {
            Section {
                Toggle(isOn: $menuBar.visible) {
                    Text("Icône dans la barre des menus")
                    Text("Démarrer, afficher et arrêter les machines sans ouvrir de fenêtre. Avec l'icône, Ferrovisor reste ouvert quand vous fermez ses fenêtres.")
                }
            }
            Section {
                Toggle(isOn: $updates.automatic) {
                    Text("Rechercher les nouvelles versions chaque jour")
                    Text("Une question par jour à GitHub, sans donnée de votre Mac. Rien n'est installé sans vous.")
                }
            }
        }
        .formStyle(.grouped)
        .frame(width: 460)
        .fixedSize(horizontal: false, vertical: true)
        .tint(.rust)
    }
}

/// Suppression, arrêt forcé et matériel : portés par la fenêtre principale et liés à un nom de VM,
/// donc utilisables depuis la fiche comme depuis les menus.
struct MachineDialogs: ViewModifier {
    @Environment(AppModel.self) private var model

    func body(content: Content) -> some View {
        content
            .confirmationDialog(
                "Supprimer « \(model.deleting ?? "") » ?",
                isPresented: shown(\.deleting), titleVisibility: .visible, presenting: model.deleting
            ) { name in
                Button("Supprimer définitivement", role: .destructive) { Task { await model.delete(name) } }
            } message: { _ in
                Text("La VM et son disque seront supprimés. Cette action est irréversible.")
            }
            .confirmationDialog(
                "Forcer l'arrêt de « \(model.forcingStop ?? "") » ?",
                isPresented: shown(\.forcingStop), titleVisibility: .visible, presenting: model.forcingStop
            ) { name in
                Button("Forcer l'arrêt", role: .destructive) { Task { await model.stop(name, force: true) } }
            } message: { _ in
                Text("La VM est coupée comme si on débranchait l'ordinateur : le travail non enregistré est perdu.")
            }
            .sheet(isPresented: shown(\.editingHardware)) {
                if let vm = model.vms.first(where: { $0.name == model.editingHardware }) { HardwareSheet(vm: vm) }
            }
    }

    private func shown(_ key: ReferenceWritableKeyPath<AppModel, String?>) -> Binding<Bool> {
        Binding(get: { model[keyPath: key] != nil }, set: { if !$0 { model[keyPath: key] = nil } })
    }
}
