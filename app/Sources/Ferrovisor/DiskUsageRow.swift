import FerrovisorKit
import SwiftUI

/// Place occupée sur le Mac par le disque de la VM, et le bouton qui rend celle qui ne sert plus.
struct DiskUsageRow: View {
    let vm: VmInfo
    let model: AppModel
    @State private var used: UInt64?
    @State private var freed: UInt64?
    @State private var working = false

    private var agent: AgentModel? { vm.state == .running ? model.agents[vm.name] : nil }

    var body: some View {
        LabeledContent("Place occupée sur le Mac") {
            HStack {
                if let freed {
                    Text("\(gibibytes(freed)) rendus").foregroundStyle(.secondary)
                }
                if let used { Text(gibibytes(used)).monospacedDigit() }
                if working { ProgressView().controlSize(.small) }
                Button("Libérer la place") { Task { await reclaim() } }
                    .help("Rend au Mac la place des fichiers supprimés dans la VM (VM en marche)")
                    .disabled(working || agent?.isConnected != true || vm.paused)
            }
        }
        .task(id: "\(vm.id) \(vm.state)") {
            freed = nil
            used = try? await model.service.diskUsage(vm.name)
        }
    }

    private func reclaim() async {
        guard let agent else { return }
        working = true
        defer { working = false }
        do {
            let before = try await model.service.diskUsage(vm.name)
            try await agent.reclaimSpace()
            let after = try await model.service.diskUsage(vm.name)
            used = after
            freed = before > after ? before - after : 0
        } catch {
            model.errorMessage = message(for: error)
        }
    }
}

/// Taille en Gio, l'unité des réglages de disque et de mémoire.
func gibibytes(_ bytes: UInt64) -> String {
    let gib = (Double(bytes) / Double(1 << 30)).formatted(.number.precision(.fractionLength(0...1)))
    return String(localized: "\(gib) Gio")
}
