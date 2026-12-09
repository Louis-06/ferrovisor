import FerrovisorKit
import SwiftUI

struct DetailView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openWindow) private var openWindow
    let vm: VmInfo

    private var busyLabel: String? { model.pending[vm.name] }
    private var isStopped: Bool { vm.state == .stopped }
    private var isRunning: Bool { vm.state == .running }
    private var hasAppDisplay: Bool { vm.displayFrontend == .app }

    var body: some View {
        @Bindable var model = model
        return ScrollView {
            VStack(alignment: .leading, spacing: 20) {
                header
                if let label = busyLabel {
                    HStack(spacing: 10) {
                        ProgressView().controlSize(.small)
                        Text(label)
                    }
                    .padding(10)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .background(.quaternary, in: RoundedRectangle(cornerRadius: 8))
                }
                specs
                actions
            }
            .padding(24)
            .frame(maxWidth: .infinity, alignment: .leading)
        }
        .confirmationDialog(
            "Supprimer « \(vm.name) » ?",
            isPresented: $model.confirmingDelete,
            titleVisibility: .visible
        ) {
            Button("Supprimer définitivement", role: .destructive) {
                Task { await model.delete(vm.name) }
            }
        } message: {
            Text("La VM et son disque seront supprimés. Cette action est irréversible.")
        }
    }

    private var header: some View {
        HStack(spacing: 12) {
            Image(systemName: "desktopcomputer").font(.system(size: 34)).foregroundStyle(Color.rust)
            VStack(alignment: .leading, spacing: 4) {
                Text(vm.name).font(.largeTitle.bold())
                HStack(spacing: 6) {
                    Circle().fill(vm.state.color).frame(width: 10, height: 10)
                    Text(vm.state.label).foregroundStyle(.secondary)
                }
            }
        }
    }

    private var specs: some View {
        Grid(alignment: .leading, horizontalSpacing: 20, verticalSpacing: 8) {
            row("Système", vm.os)
            row("vCPU", "\(vm.cpus)")
            row("Mémoire", "\(vm.memoryMib / 1024) Gio (\(vm.memoryMib) Mio)")
            row("Disque", "\(vm.diskGib) Gio")
            row("Écran", hasAppDisplay ? "Fenêtre Ferrovisor" : "Fenêtre QEMU")
            row(
                "Clavier",
                vm.keyboardMode == .translate
                    ? "Traduction des caractères (Windows Français)" : "Positions physiques")
            row("ISO attachée", vm.installIso.map { URL(fileURLWithPath: $0).lastPathComponent } ?? "Aucune")
            row("Outils Ferrovisor", vm.toolsAttached ? "Média attaché (lecteur FV_TOOLS)" : "Non attaché")
            row("Agent", agentText)
            row("Identifiant", vm.id)
        }
    }

    /// « 2560×1600 (Retina, ajusté à la fenêtre) » quand l'écran est ouvert, sinon les réglages.
    private var displayText: String {
        DisplayGeometry.summary(
            size: isRunning ? model.displaySizes[vm.name] : nil,
            auto: vm.displayResize == .auto, retina: vm.displayRetina)
    }

    private var agentText: String {
        guard isRunning else { return "VM arrêtée" }
        return model.agents[vm.name]?.statusText ?? "non connecté"
    }

    private func row(_ title: String, _ value: String) -> some View {
        GridRow {
            Text(title).foregroundStyle(.secondary)
            Text(value).textSelection(.enabled)
        }
    }

    private var actions: some View {
        let idle = busyLabel == nil
        return VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 12) {
                ControlGroup {
                    Button {
                        Task {
                            if await model.start(vm.name), hasAppDisplay {
                                openWindow(id: "display", value: vm.name)
                            }
                        }
                    } label: {
                        Label("Démarrer", systemImage: "play.fill")
                    }
                    .help("Démarrer la VM")
                    .disabled(!idle || !isStopped)

                    Button {
                        Task { await model.stop(vm.name, force: false) }
                    } label: {
                        Label("Arrêter", systemImage: "stop.fill")
                    }
                    .help("Éteindre la VM proprement (ACPI)")
                    .disabled(!idle || !isRunning)

                    Button {
                        Task { await model.stop(vm.name, force: true) }
                    } label: {
                        Label("Forcer l'arrêt", systemImage: "bolt.fill")
                    }
                    .help("Couper la VM immédiatement, sans prévenir l'invité")
                    .disabled(!idle || !isRunning)
                }
                .fixedSize()

                Button {
                    openWindow(id: "display", value: vm.name)
                } label: {
                    Label("Afficher l'écran", systemImage: "display")
                }
                .help("Ouvrir la fenêtre de l'écran de la VM")
                .disabled(!isRunning || !hasAppDisplay)
            }

            HStack(spacing: 12) {
                Button {
                    Task { await model.eject(vm.name) }
                } label: {
                    Label("Éjecter l'ISO", systemImage: "eject.fill")
                }
                .disabled(!idle || !isStopped || vm.installIso == nil)

                Button {
                    Task { await model.attachTools(vm.name) }
                } label: {
                    Label("Installer les outils Ferrovisor", systemImage: "wrench.and.screwdriver")
                }
                .help("Attache le média FV_TOOLS (pilotes réseau et virtio), même VM en cours")
                .disabled(!idle || vm.toolsAttached)

                Button {
                    Task { await model.detachTools(vm.name) }
                } label: {
                    Label("Retirer le média des outils", systemImage: "eject")
                }
                .disabled(!idle || !vm.toolsAttached)
            }

            Toggle(
                "Partager le presse-papiers",
                isOn: Binding(
                    get: { vm.clipboardSharing },
                    set: { on in Task { await model.setClipboardSharing(vm.name, on) } })
            )
            .help("Copier-coller du texte entre le Mac et Windows (nécessite l'agent Ferrovisor)")

            if vm.toolsAttached || model.toolsHint[vm.name] != nil {
                Label(AppModel.toolsHintText, systemImage: "info.circle")
                    .foregroundStyle(.secondary)
                    .lineLimit(2)
            }

            HStack(spacing: 12) {
                Button {
                    model.revealInFinder(vm.name)
                } label: {
                    Label("Afficher dans le Finder", systemImage: "folder")
                }

                Button(role: .destructive) {
                    model.confirmingDelete = true
                } label: {
                    Label("Supprimer", systemImage: "trash")
                }
                .disabled(!idle || !isStopped)
            }
        }
        .lineLimit(1)
    }
}
