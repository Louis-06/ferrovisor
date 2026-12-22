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
            NavigationSplitView {
                SidebarView()
                    .navigationSplitViewColumnWidth(min: 200, ideal: 240)
            } detail: {
                if let vm = model.selectedVM {
                    DetailView(vm: vm)
                } else {
                    ContentUnavailableView(
                        "Aucune VM sélectionnée",
                        systemImage: "desktopcomputer",
                        description: Text("Sélectionnez une machine virtuelle ou créez-en une avec « + ».")
                    )
                }
            }
        }
        .tint(.rust)
        .sheet(isPresented: $model.showNewVM) { NewVMSheet() }
        .sheet(
            isPresented: Binding(
                get: { model.cloneUI.source != nil },
                set: { if !$0 && !model.cloneUI.working { model.cloneUI.source = nil } })
        ) { CloneSheet() }
        .sheet(
            isPresented: Binding(
                get: { model.convertUI.vm != nil },
                set: { if !$0 && !model.convertUI.working { model.convertUI.vm = nil } })
        ) { ConvertSheet() }
        .alert(
            "Erreur",
            isPresented: Binding(
                // Une fenêtre Écran clé porte sa propre alerte (voir DisplayWindow).
                get: { model.errorMessage != nil && model.keyDisplayVM == nil },
                set: { if !$0 { model.errorMessage = nil } }
            ),
            actions: { Button("OK", role: .cancel) {} },
            message: { Text(model.errorMessage ?? "") }
        )
        // Rafraîchissement toutes les 2 s tant que la fenêtre est visible.
        .task {
            await model.loadDoctor()
            while !Task.isCancelled {
                await model.refresh()
                try? await Task.sleep(for: .seconds(2))
            }
        }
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
        case .stopped: "Arrêtée"
        case .starting: "Démarrage"
        case .running: "En cours"
        case .stopping: "Arrêt en cours"
        case .error(let message): "Erreur : \(message)"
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
            ForEach(model.vms, id: \.name) { vm in
                HStack(spacing: 10) {
                    Circle().fill(vm.state.color).frame(width: 10, height: 10)
                    VStack(alignment: .leading, spacing: 1) {
                        Text(vm.name).fontWeight(.medium)
                        if let tag = engineLegacyTag(native: vm.engineNative) {
                            Text("\(vm.os) · \(tag)").font(.caption).foregroundStyle(.orange)
                        } else {
                            Text(vm.os).font(.caption).foregroundStyle(.secondary)
                        }
                    }
                }
                .tag(vm.name)
                .contextMenu {
                    Button("Instantanés…") { openWindow(id: "snapshots", value: vm.name) }
                    Button("Cloner…") {
                        model.cloneUI.start(source: vm.name, existing: model.vms.map(\.name))
                    }
                    .disabled(vm.state != .stopped || model.pending[vm.name] != nil)
                }
            }
        }
        .overlay {
            if model.vms.isEmpty {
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
}
