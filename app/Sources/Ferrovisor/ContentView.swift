import AppKit
import FerrovisorKit
import SwiftUI

struct ContentView: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var model = model
        VStack(spacing: 0) {
            if !model.missingTools.isEmpty {
                MissingToolsBanner(tools: model.missingTools)
            }
            if let release = model.updates.available {
                UpdateBanner(release: release, updates: model.updates)
            }
            NavigationSplitView {
                SidebarView()
                    .navigationSplitViewColumnWidth(min: 200, ideal: 240)
            } detail: {
                if let vm = model.selectedVM {
                    DetailView(vm: vm)
                } else if model.loaded {
                    ContentUnavailableView {
                        Label("Aucune machine virtuelle", systemImage: "desktopcomputer")
                    } description: {
                        Text("Créez une machine Windows 11 ou Linux pour commencer.")
                    } actions: {
                        Button("Nouvelle machine virtuelle…") { model.openNewVM() }
                            .buttonStyle(.borderedProminent)
                    }
                }
            }
        }
        .tint(.rust)
        .sheet(isPresented: $model.showNewVM) { NewVMSheet() }
        .sheet(isPresented: Binding(get: { model.updates.showing }, set: { model.updates.showing = $0 })) {
            if let release = model.updates.available { UpdateSheet(release: release, model: model) }
        }
        .sheet(
            isPresented: Binding(
                get: { model.cloneUI.source != nil },
                set: { if !$0 && !model.cloneUI.working { model.cloneUI.source = nil } })
        ) { CloneSheet() }
        .sheet(
            isPresented: Binding(
                get: { model.importUI.file != nil },
                set: { if !$0 && !model.importUI.working { model.importUI.file = nil } })
        ) { ImportSheet() }
        .onOpenURL { url in
            if url.isFileURL { Task { await model.openImport(url) } }
        }
        .modifier(MachineDialogs())
        .alert(
            "Abandonner l'état suspendu ?",
            isPresented: Binding(
                get: { model.discarding != nil }, set: { if !$0 { model.discarding = nil } }),
            presenting: model.discarding,
            actions: { name in
                Button("Abandonner", role: .destructive) { Task { await model.discardSuspended(name) } }
                Button("Annuler", role: .cancel) {}
            },
            message: { name in
                Text("« \(name) » démarrera comme après une coupure de courant : le travail non enregistré dans ses logiciels sera perdu.")
            }
        )
        .alert(
            model.updates.outcome == .upToDate ? "Ferrovisor est à jour" : "Recherche impossible",
            isPresented: Binding(
                get: { model.updates.outcome != nil },
                set: { if !$0 { model.updates.outcome = nil } }),
            actions: { Button("OK", role: .cancel) {} },
            message: {
                if case .failed(let text) = model.updates.outcome { Text(text) }
            }
        )
        .task { await model.updates.checkIfDue() }
        .task { await model.loadDoctor() }
    }
}

struct MissingToolsBanner: View {
    let tools: [ToolCheck]
    /// App installée (ni `build/`, ni dossier de développement) : les composants sont livrés dans
    /// l'app, les scripts de construction du dépôt n'existent pas chez l'utilisateur.
    private var installed: Bool {
        let path = Bundle.main.bundlePath
        return path.hasSuffix(".app") && !path.contains("/build/")
    }
    private var command: String { installed ? "" : missingToolsCommand(missing: tools) }

    var body: some View {
        HStack(spacing: 10) {
            Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.yellow)
            VStack(alignment: .leading, spacing: 2) {
                Text("Outils manquants : \(tools.map(\.name).joined(separator: ", "))")
                    .fontWeight(.semibold)
                if !command.isEmpty {
                    Text(command).font(.system(.body, design: .monospaced)).textSelection(.enabled)
                } else if installed {
                    Text("Cette installation est incomplète : réinstallez Ferrovisor depuis l'image disque (détail : « fvctl doctor »).")
                        .font(.callout)
                }
            }
            Spacer()
            if !command.isEmpty {
                Button("Copier la commande") {
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(command, forType: .string)
                }
            }
        }
        .padding(10)
        .background(Color.yellow.opacity(0.15))
    }
}

extension VmState {
    var label: String {
        switch self {
        case .stopped: String(localized: "Arrêtée")
        case .starting: String(localized: "Démarrage")
        case .running: String(localized: "En cours")
        case .stopping: String(localized: "Arrêt en cours")
        case .error(let message): String(localized: "Erreur : \(message)")
        }
    }

    var color: Color {
        switch self {
        case .stopped: .gray
        case .starting, .stopping: .orange
        case .running: .green
        case .error: .red
        }
    }
}

struct SidebarView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        @Bindable var model = model
        List(selection: $model.selection) {
            rows(model.vms.filter { !$0.template })
            let templates = model.vms.filter(\.template)
            if !templates.isEmpty {
                Section("Modèles") { rows(templates) }
            }
        }
        // Clic droit, et double-clic : ouvrir l'écran, ou démarrer une VM arrêtée.
        .contextMenu(forSelectionType: String.self) { names in
            if let vm = vm(names) { menu(vm) }
        } primaryAction: { names in
            guard let vm = vm(names) else { return }
            if vm.state == .running {
                openWindow(id: "display", value: vm.name)
            } else if vm.template {
                clone(vm)
            } else if canStart(vm) {
                start(vm)
            }
        }
        .overlay {
            if model.loaded, model.vms.isEmpty {
                Text("Aucune VM").foregroundStyle(.secondary)
            }
        }
        .toolbar {
            ToolbarItem {
                Button("Nouvelle machine virtuelle", systemImage: "plus") {
                    model.openNewVM()
                }
                .help("Nouvelle machine virtuelle (⌘N)")
            }
        }
    }

    private func vm(_ names: Set<String>) -> VmInfo? {
        names.first.flatMap { n in model.vms.first { $0.name == n } }
    }

    private func rows(_ vms: [VmInfo]) -> some View {
        ForEach(vms, id: \.name) { vm in
            SidebarRow(vm: vm, busy: model.pending[vm.name] != nil).tag(vm.name)
        }
    }

    private func clone(_ vm: VmInfo) {
        model.cloneUI.start(source: vm.name, existing: model.vms.map(\.name))
    }

    private func canStart(_ vm: VmInfo) -> Bool {
        vm.state == .stopped && vm.engineNative && model.pending[vm.name] == nil
    }

    private func start(_ vm: VmInfo) {
        Task {
            if await model.start(vm.name) { openWindow(id: "display", value: vm.name) }
        }
    }

    @ViewBuilder private func menu(_ vm: VmInfo) -> some View {
        let idle = model.pending[vm.name] == nil
        if vm.state == .running {
            Button("Afficher l'écran") { openWindow(id: "display", value: vm.name) }
        } else if !vm.template {
            Button(vm.startLabel) { start(vm) }.disabled(!canStart(vm))
        }
        PowerMenu(vm: vm, model: model)
        Divider()
        Button("Instantanés…") { openWindow(id: "snapshots", value: vm.name) }
        Button(vm.cloneLabel) { clone(vm) }
            .disabled(vm.state != .stopped || vm.suspended || !idle)
        TemplateButton(vm: vm, model: model)
        ExportButton(vm: vm, model: model)
        Divider()
        Button("Afficher dans le Finder") { model.revealInFinder(vm.name) }
    }
}

/// Une VM de la liste : icône du système, nom, état.
private struct SidebarRow: View {
    let vm: VmInfo
    let busy: Bool

    var body: some View {
        HStack(spacing: 10) {
            VmIcon(vm: vm, size: 28)
            VStack(alignment: .leading, spacing: 1) {
                Text(vm.name).fontWeight(.medium).lineLimit(1).truncationMode(.middle)
                if let tag = engineLegacyTag(native: vm.engineNative) {
                    Text(tag).font(.caption).foregroundStyle(.orange)
                } else {
                    Text(vm.stateLabel).font(.caption).foregroundStyle(.secondary).lineLimit(1)
                }
            }
            Spacer(minLength: 4)
            if busy {
                ProgressView().controlSize(.small)
            } else if vm.state != .stopped || vm.suspended {
                Circle().fill(vm.stateColor).frame(width: 8, height: 8)
            }
        }
        .padding(.vertical, 3)
        .accessibilityElement(children: .combine)
    }
}
