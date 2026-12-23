import FerrovisorKit
import SwiftUI

/// Feuille « Modifier le matériel » : processeurs, mémoire et disque d'une VM arrêtée.
struct HardwareSheet: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    let vm: VmInfo

    @State private var cpus: Int
    @State private var memoryGiB: Double
    @State private var diskGiB: Int
    @State private var error: String?
    @State private var working = false

    init(vm: VmInfo) {
        self.vm = vm
        _cpus = State(initialValue: Int(vm.cpus))
        _memoryGiB = State(initialValue: Double(vm.memoryMib) / 1024)
        _diskGiB = State(initialValue: Int(vm.diskGib))
    }

    private var maxMemoryGiB: Double { max(2, Double(model.limits.maxVmMemoryMib / 1024)) }
    /// Une mémoire réglée au Mio près (`fvctl`) n'est pas arrondie si le curseur n'a pas bougé.
    private var memoryMib: UInt64 {
        memoryGiB == Double(vm.memoryMib) / 1024 ? vm.memoryMib : UInt64(memoryGiB * 1024)
    }
    private var changed: Bool {
        cpus != Int(vm.cpus) || memoryMib != vm.memoryMib || diskGiB != Int(vm.diskGib)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text("Matériel de « \(vm.name) »").font(.title2.bold())
            Form {
                Stepper("Processeur : \(cpus) cœurs", value: $cpus, in: 1...Int(max(1, model.limits.cpus)))
                VStack(alignment: .leading) {
                    Text("Mémoire : \(memoryGiB.formatted(.number.precision(.fractionLength(0...1)))) Gio")
                    Slider(value: $memoryGiB, in: 1...maxMemoryGiB, step: 1)
                }
                VStack(alignment: .leading, spacing: 4) {
                    Stepper(value: $diskGiB, in: Int(vm.diskGib)...8192, step: 16) {
                        HStack {
                            Text("Disque")
                            Spacer()
                            TextField("Disque", value: $diskGiB, format: .number.grouping(.never))
                                .labelsHidden().multilineTextAlignment(.trailing).frame(width: 70)
                            Text("Gio")
                        }
                    }
                    Text("Le disque peut grandir, jamais rétrécir. L'espace ajouté est donné au système au prochain démarrage et n'occupe le Mac que lorsqu'il est rempli.")
                        .font(.caption).foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .formStyle(.grouped)
            if let error { Text(error).foregroundStyle(.red).textSelection(.enabled) }
            HStack {
                if working { ProgressView().controlSize(.small) }
                Spacer()
                Button("Annuler", role: .cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button("Enregistrer") { save() }
                    .keyboardShortcut(.defaultAction)
                    .buttonStyle(.borderedProminent)
                    .disabled(working || !changed)
            }
        }
        .padding(20)
        .frame(width: 480)
    }

    private func save() {
        working = true
        error = nil
        Task {
            error = await model.updateHardware(
                vm.name, cpus: UInt32(cpus), memoryMib: memoryMib, diskGib: UInt64(max(0, diskGiB)))
            working = false
            if error == nil { dismiss() }
        }
    }
}
