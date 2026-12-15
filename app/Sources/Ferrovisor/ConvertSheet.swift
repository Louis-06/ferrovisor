import FerrovisorKit
import SwiftUI

/// Feuille de confirmation de la conversion de moteur.
struct ConvertSheet: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        let ui = model.convertUI
        let name = ui.vm ?? ""
        return VStack(alignment: .leading, spacing: 14) {
            Text("Convertir « \(name) » vers \(ui.toNative ? "le moteur natif" : "QEMU")")
                .font(.title2.bold())
            if ui.loading {
                HStack { ProgressView().controlSize(.small); Text("Analyse de la VM…") }
            } else if let plan = ui.plan {
                ScrollView {
                    Text(
                        plan.possible
                            ? EngineSummary.convertMessage(vm: name, plan: plan)
                            : EngineSummary.convertRefusal(plan)
                    )
                    .textSelection(.enabled)
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
                .frame(maxHeight: 320)
            }
            if ui.working, let f = model.progress[name] {
                ProgressView(value: f)
            }
            if let error = ui.error {
                Text(error).foregroundStyle(.red).textSelection(.enabled)
            }
            HStack {
                if ui.working { ProgressView().controlSize(.small) }
                Spacer()
                Button("Annuler", role: .cancel) { ui.vm = nil }
                    .keyboardShortcut(.cancelAction)
                    .disabled(ui.working)
                Button("Convertir") { Task { await model.convertEngine() } }
                    .keyboardShortcut(.defaultAction)
                    .buttonStyle(.borderedProminent)
                    .disabled(ui.working || ui.loading || ui.plan?.possible != true)
            }
        }
        .padding(20)
        .frame(width: 520)
    }
}
