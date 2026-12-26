import FerrovisorKit
import SwiftUI
import UniformTypeIdentifiers

/// Fichier `.ferrovisor` : une VM complète, à copier ailleurs.
private let exportType = UTType(filenameExtension: "ferrovisor", conformingTo: .data) ?? .data

/// État de la feuille « Importer une VM ».
@MainActor @Observable
final class ImportUI {
    var file: URL?
    var diskBytes: UInt64 = 0
    var newName = ""
    var working = false
    var fraction: Double?
    var error: String?
}

extension AppModel {
    /// Demande où écrire la VM, puis l'exporte.
    func exportVM(_ name: String) async {
        let panel = NSSavePanel()
        panel.allowedContentTypes = [exportType]
        panel.nameFieldStringValue = "\(name).ferrovisor"
        panel.message = String(
            localized: "Le fichier contient tout le disque de la VM, sans ses instantanés. Gardez-le comme la VM elle-même.")
        panel.prompt = String(localized: "Exporter")
        guard panel.runModal() == .OK, let url = panel.url else { return }
        await runLong(name, String(localized: "Export de la VM")) { progress in
            try await service.exportVM(name, to: url.path, progress: progress)
            NSWorkspace.shared.activateFileViewerSelecting([url])
        }
    }

    func chooseImport() {
        let panel = NSOpenPanel()
        panel.allowedContentTypes = [exportType]
        panel.prompt = String(localized: "Choisir")
        panel.message = String(localized: "VM exportée par Ferrovisor (fichier .ferrovisor)")
        guard panel.runModal() == .OK, let url = panel.url else { return }
        Task { await openImport(url) }
    }

    /// Ouvre la feuille d'import pour `url` (choisi, ou double-cliqué dans le Finder).
    func openImport(_ url: URL) async {
        guard !importUI.working else { return }
        do {
            let summary = try await service.inspectExport(url.path)
            importUI.newName = summary.freeName
            importUI.diskBytes = summary.diskBytes
            importUI.error = nil
            importUI.fraction = nil
            importUI.file = url
        } catch {
            errorMessage = message(for: error)
        }
    }

    func importVM() async {
        let ui = importUI
        guard let file = ui.file else { return }
        ui.working = true
        ui.error = nil
        criticalOperations += 1
        do {
            let info = try await service.importVM(
                file.path, name: ui.newName.trimmingCharacters(in: .whitespaces),
                progress: { _, fraction in Task { @MainActor in ui.fraction = fraction } })
            ui.file = nil
            await refresh()
            selection = info.name
        } catch {
            ui.error = message(for: error)
        }
        ui.fraction = nil
        ui.working = false
        criticalOperations -= 1
    }
}

struct ImportSheet: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var ui = model.importUI
        let valid = snapshotIsValidVmName(name: ui.newName.trimmingCharacters(in: .whitespaces))
        return VStack(alignment: .leading, spacing: 14) {
            Text("Importer une VM").font(.title2.bold())
            Form {
                TextField("Nom de la VM", text: $ui.newName).disabled(ui.working)
                if !ui.newName.isEmpty && !valid {
                    Text("1 à 64 caractères parmi A-Z a-z 0-9 espace _ -")
                        .font(.caption).foregroundStyle(.red)
                }
                LabeledContent("Fichier", value: ui.file?.lastPathComponent ?? "")
                LabeledContent("Taille du disque") {
                    Text(Int64(clamping: ui.diskBytes), format: .byteCount(style: .memory))
                }
            }
            .formStyle(.grouped)
            Text(
                "Dossiers partagés, règles USB et réseaux ne sont pas repris : réglez-les ensuite. N'importez que des VM dont vous connaissez l'origine."
            )
            .font(.caption).foregroundStyle(.secondary).fullText()
            if let error = ui.error {
                Text(error).foregroundStyle(.red).textSelection(.enabled).fullText()
            }
            HStack {
                if ui.working {
                    if let f = ui.fraction {
                        ProgressView(value: f).frame(width: 180)
                    } else {
                        ProgressView().controlSize(.small)
                    }
                }
                Spacer()
                Button("Annuler", role: .cancel) { ui.file = nil }
                    .keyboardShortcut(.cancelAction)
                    .disabled(ui.working)
                Button("Importer") { Task { await model.importVM() } }
                    .keyboardShortcut(.defaultAction)
                    .buttonStyle(.borderedProminent)
                    .disabled(ui.working || !valid)
            }
        }
        .padding(20)
        .frame(width: 480)
    }
}

struct ExportButton: View {
    let vm: VmInfo
    let model: AppModel

    var body: some View {
        Button("Exporter…") { Task { await model.exportVM(vm.name) } }
            .help("Écrit la VM dans un seul fichier, à copier sur un autre Mac ou un disque de sauvegarde")
            .disabled(
                model.pending[vm.name] != nil || vm.state != .stopped || vm.suspended || !vm.engineNative
                    || vm.installPhase != .none)
    }
}
