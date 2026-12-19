import FerrovisorKit
import SwiftUI

/// Feuille « Cloner… » : nouveau nom et options.
struct CloneSheet: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var ui = model.cloneUI
        let source = ui.source ?? ""
        let valid = SnapshotLogic.isValidVMName(ui.newName.trimmingCharacters(in: .whitespaces))
        let isLinux = model.vms.first { $0.name == source }?.isLinux ?? false
        return VStack(alignment: .leading, spacing: 14) {
            Text("Cloner « \(source) »").font(.title2.bold())
            Text("Copie instantanée (APFS) : le clone ne prend presque aucune place au départ.")
                .foregroundStyle(.secondary)
            Form {
                TextField("Nom du clone", text: $ui.newName)
                if !ui.newName.isEmpty && !valid {
                    Text("1 à 64 caractères parmi A-Z a-z 0-9 espace _ -")
                        .font(.caption).foregroundStyle(.red)
                }
                Toggle("Garder les instantanés", isOn: $ui.keepSnapshots)
                if isLinux {
                    // Linux : pas de TPM, mais une identité à renouveler (nom d'hôte, clés, MAC).
                    Text(SnapshotLogic.cloneLinuxNote).font(.caption).foregroundStyle(.secondary)
                } else {
                    Toggle("Réinitialiser le TPM", isOn: $ui.freshTPM)
                    if ui.freshTPM {
                        Label(SnapshotLogic.freshTpmWarning, systemImage: "exclamationmark.triangle")
                            .font(.caption).foregroundStyle(.orange)
                    } else {
                        Text("Clone identique : le TPM est copié (aucune clé de récupération à saisir).")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    Text(SnapshotLogic.cloneDuplicateNote).font(.caption).foregroundStyle(.secondary)
                }
            }
            .formStyle(.grouped)
            if let error = ui.error {
                Text(error).foregroundStyle(.red).textSelection(.enabled)
            }
            HStack {
                if ui.working { ProgressView().controlSize(.small) }
                Spacer()
                Button("Annuler", role: .cancel) { ui.source = nil }
                    .keyboardShortcut(.cancelAction)
                    .disabled(ui.working)
                Button("Cloner") { Task { await model.cloneVM() } }
                    .keyboardShortcut(.defaultAction)
                    .buttonStyle(.borderedProminent)
                    .disabled(ui.working || !valid)
            }
        }
        .padding(20)
        .frame(width: 480)
    }
}
