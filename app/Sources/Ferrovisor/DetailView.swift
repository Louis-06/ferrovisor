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
                        if let f = model.progress[vm.name] {
                            ProgressView(value: f).frame(width: 140)
                        } else {
                            ProgressView().controlSize(.small)
                        }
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

    /// Section « Partage » : dossier du Mac monté comme lecteur dans Windows (via l'agent).
    private func sharing(idle: Bool) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Partage").font(.headline)
            Toggle(
                "Partager un dossier du Mac",
                isOn: Binding(
                    get: { vm.shareFolder != nil },
                    set: { on in
                        Task {
                            if on { await model.chooseShareFolder(vm.name) }
                            else { await model.clearShare(vm.name) }
                        }
                    })
            )
            .help("Monte un dossier du Mac comme lecteur \(vm.shareDriveLetter): dans Windows (Samba, nécessite l'agent)")
            .disabled(!idle)

            if let folder = vm.shareFolder {
                HStack(spacing: 10) {
                    Text(folder).foregroundStyle(.secondary).lineLimit(1).truncationMode(.middle)
                        .textSelection(.enabled)
                    Button("Choisir…") { Task { await model.chooseShareFolder(vm.name) } }
                        .disabled(!idle)
                }
                Toggle(
                    "Lecture seule",
                    isOn: Binding(
                        get: { vm.shareReadOnly },
                        set: { ro in Task { await model.setShareReadOnly(vm.name, ro) } })
                )
                .disabled(!idle)
                Text(shareStatusText).foregroundStyle(.secondary)
            }
            if let hint = model.shareHint[vm.name] {
                Label(hint, systemImage: "exclamationmark.triangle").foregroundStyle(.orange)
            }
            if !model.sambaInstalled {
                Label("Samba n'est pas installé : brew install samba", systemImage: "info.circle")
                    .foregroundStyle(.secondary)
            }
        }
    }

    /// « Monté sur Z: », échec signalé par l'agent, ou ce qui se passera au prochain démarrage.
    private var shareStatusText: String {
        guard isRunning else { return "Sera monté sur \(vm.shareDriveLetter): au prochain démarrage de Windows." }
        guard let agent = model.agents[vm.name], agent.isConnected else {
            return "Agent non connecté : montage en attente."
        }
        guard let m = agent.mount else { return "Montage en attente de l'agent…" }
        return m.ok ? "Monté sur \(m.letter): (\(m.message))" : "Échec du montage : \(m.message)"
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

            HStack(spacing: 12) {
                Button {
                    openWindow(id: "snapshots", value: vm.name)
                } label: {
                    Label("Instantanés…", systemImage: "camera")
                }
                .help("Prendre un instantané, revenir à un état précédent")

                Button {
                    model.cloneUI.start(source: vm.name, existing: model.vms.map(\.name))
                } label: {
                    Label("Cloner…", systemImage: "square.on.square")
                }
                .help("Copie instantanée de la VM (arrêtée)")
                .disabled(!idle || !isStopped)
            }

            sharing(idle: idle)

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
