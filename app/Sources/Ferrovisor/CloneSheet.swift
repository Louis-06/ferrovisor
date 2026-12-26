import FerrovisorKit
import SwiftUI

/// Feuille « Cloner… » : nouveau nom et options.
struct CloneSheet: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var ui = model.cloneUI
        let source = ui.source ?? ""
        let valid = snapshotIsValidVmName(name: ui.newName.trimmingCharacters(in: .whitespaces))
        let vm = model.vms.first { $0.name == source }
        let isLinux = vm?.isLinux ?? false
        let fromTemplate = vm?.template ?? false
        let snapshots = model.snapshotUI.list[source] ?? []
        return VStack(alignment: .leading, spacing: 14) {
            Text(fromTemplate ? "Nouvelle VM à partir de « \(source) »" : "Cloner « \(source) »")
                .font(.title2.bold())
            Text("Copie instantanée (APFS) : le clone ne prend presque aucune place au départ.")
                .foregroundStyle(.secondary)
            Form {
                TextField(fromTemplate ? "Nom de la VM" : "Nom du clone", text: $ui.newName)
                if !ui.newName.isEmpty && !valid {
                    Text("1 à 64 caractères parmi A-Z a-z 0-9 espace _ -")
                        .font(.caption).foregroundStyle(.red)
                }
                if !snapshots.isEmpty {
                    Picker("État copié", selection: $ui.snapshot) {
                        Text("Actuel").tag(String?.none)
                        ForEach(snapshots, id: \.id) { Text($0.name).tag(String?.some($0.id)) }
                    }
                    if ui.snapshot != nil {
                        Text("Le disque, le TPM et les réglages de l'instantané, sans sa mémoire.")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    Toggle("Garder les instantanés", isOn: $ui.keepSnapshots)
                }
                if !fromTemplate {
                    Toggle("Créer un modèle", isOn: $ui.template)
                        .help("Le clone ne démarre pas et sert à créer d'autres VM")
                }
                if isLinux {
                    // Linux : pas de TPM, mais une identité à renouveler (nom d'hôte, clés, MAC).
                    Text(snapshotCloneLinuxNote()).font(.caption).foregroundStyle(.secondary)
                } else {
                    Toggle("Réinitialiser le TPM", isOn: $ui.freshTPM)
                    if ui.freshTPM {
                        Label(snapshotFreshTpmWarning(), systemImage: "exclamationmark.triangle")
                            .font(.caption).foregroundStyle(.orange)
                    } else {
                        Text("Clone identique : le TPM est copié (aucune clé de récupération à saisir).")
                            .font(.caption).foregroundStyle(.secondary)
                    }
                    Text(snapshotCloneDuplicateNote()).font(.caption).foregroundStyle(.secondary)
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
                Button(fromTemplate ? "Créer" : "Cloner") { Task { await model.cloneVM() } }
                    .keyboardShortcut(.defaultAction)
                    .buttonStyle(.borderedProminent)
                    .disabled(ui.working || !valid)
            }
        }
        .padding(20)
        .frame(width: 480)
        .task { await model.loadSnapshots(source) }
    }
}
