import FerrovisorKit
import SwiftUI

struct DetailView: View {
    @Environment(AppModel.self) private var model
    let vm: VmInfo

    private var busyLabel: String? { model.pending[vm.name] }
    private var isStopped: Bool { vm.state == .stopped }
    private var isRunning: Bool { vm.state == .running }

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
            row("ISO attachée", vm.installIso.map { URL(fileURLWithPath: $0).lastPathComponent } ?? "Aucune")
            row("Identifiant", vm.id)
        }
    }

    private func row(_ title: String, _ value: String) -> some View {
        GridRow {
            Text(title).foregroundStyle(.secondary)
            Text(value).textSelection(.enabled)
        }
    }

    private var actions: some View {
        let idle = busyLabel == nil
        return HStack {
            Button("Démarrer", systemImage: "play.fill") {
                Task { await model.start(vm.name) }
            }
            .buttonStyle(.borderedProminent)
            .disabled(!idle || !isStopped)

            Button("Arrêter", systemImage: "stop.fill") {
                Task { await model.stop(vm.name, force: false) }
            }
            .disabled(!idle || !isRunning)

            Button("Forcer l'arrêt", systemImage: "bolt.fill") {
                Task { await model.stop(vm.name, force: true) }
            }
            .disabled(!idle || !isRunning)

            Button("Éjecter l'ISO", systemImage: "eject.fill") {
                Task { await model.eject(vm.name) }
            }
            .disabled(!idle || !isStopped || vm.installIso == nil)

            Spacer()

            Button("Afficher dans le Finder", systemImage: "folder") {
                model.revealInFinder(vm.name)
            }

            Button("Supprimer", systemImage: "trash", role: .destructive) {
                model.confirmingDelete = true
            }
            .disabled(!idle || !isStopped)
        }
    }
}
