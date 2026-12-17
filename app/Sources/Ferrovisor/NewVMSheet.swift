import FerrovisorKit
import SwiftUI
import UniformTypeIdentifiers

struct NewVMSheet: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss

    private var maxMemoryGiB: Double {
        max(1, Double(model.limits.maxVmMemoryMib / 1024))
    }

    private var isoTypes: [UTType] {
        [.diskImage, UTType(filenameExtension: "iso")].compactMap { $0 }
    }

    var body: some View {
        @Bindable var draft = model.draft
        return VStack(alignment: .leading, spacing: 16) {
            Text("Nouvelle machine virtuelle").font(.title2.bold())
            Form {
                Picker("Système", selection: $draft.isLinux) {
                    Text("Windows 11 ARM").tag(false)
                    Text("Linux").tag(true)
                }
                .pickerStyle(.segmented)
                .onChange(of: draft.isLinux) { _, linux in
                    // Nom proposé tant que l'utilisateur n'a pas écrit le sien.
                    if linux, draft.name == "Windows 11" { draft.name = "Linux" }
                    if !linux, draft.name == "Linux" { draft.name = "Windows 11" }
                }

                TextField("Nom", text: $draft.name)

                if draft.isLinux {
                    Picker("Source", selection: $draft.linuxSource) {
                        ForEach(LinuxCreation.Source.allCases, id: \.self) { Text($0.title).tag($0) }
                    }
                    Picker("Distribution", selection: $draft.linuxDistro) {
                        ForEach(LinuxCreation.distros, id: \.id) { Text($0.name).tag($0.id) }
                    }
                }

                LabeledContent(
                    draft.isLinux && draft.linuxSource == .cloudImage ? "Image disque" : "Image ISO"
                ) {
                    HStack {
                        Text(draft.isoURL?.lastPathComponent ?? "Aucune")
                            .foregroundStyle(.secondary)
                            .lineLimit(1)
                            .truncationMode(.middle)
                        Button("Choisir…") { draft.importing = true }
                    }
                }

                if draft.isLinux && draft.linuxSource == .cloudImage {
                    TextField("Compte", text: $draft.linuxUser)
                    SecureField("Mot de passe", text: $draft.linuxPassword)
                    Text(
                        "Le compte est créé au premier démarrage (cloud-init). Le mot de passe n'est "
                            + "jamais enregistré en clair : seule son empreinte est écrite dans le dossier de la VM."
                    )
                    .font(.caption).foregroundStyle(.secondary)
                } else if draft.isLinux {
                    Text("L'installateur de la distribution se pilote depuis la fenêtre de la VM.")
                        .font(.caption).foregroundStyle(.secondary)
                }

                if !draft.isLinux && draft.isoURL != nil {
                    VStack(alignment: .leading, spacing: 4) {
                        Toggle("Installation automatique de Windows", isOn: $draft.unattended)
                        Text(
                            draft.unattended
                                ? "Windows 11 Pro en français, compte local « ferrovisor » sans mot de passe, "
                                    + "outils Ferrovisor installés : rien à faire, la VM redémarre seule sur le bureau "
                                    + "(une dizaine de minutes). Activez Windows ensuite avec votre propre clé."
                                : "Vous répondez vous-même aux questions de l'installation de Windows."
                        )
                        .font(.caption).foregroundStyle(.secondary)
                    }
                }

                Stepper(
                    "vCPU : \(draft.cpus)",
                    value: $draft.cpus,
                    in: 1...Int(max(1, model.limits.cpus))
                )

                VStack(alignment: .leading) {
                    Text("Mémoire : \(Int(draft.memoryGiB)) Gio")
                    Slider(value: $draft.memoryGiB, in: 1...max(2, maxMemoryGiB), step: 1)
                }

                Picker("Disque", selection: $draft.diskGiB) {
                    ForEach([64, 128, 256], id: \.self) { Text("\($0) Gio").tag($0) }
                }
                .pickerStyle(.segmented)

                Picker("Moteur", selection: $draft.engine) {
                    ForEach([EngineChoice.auto, .native, .qemu], id: \.self) {
                        Text(EngineSummary.choiceTitle($0)).tag($0)
                    }
                }
                Text(EngineSummary.newVMLine(model.service.planNewVMEngine(makeRequest(draft))))
                    .font(.caption).foregroundStyle(.secondary)
            }
            .formStyle(.grouped)

            if let error = draft.error {
                Text(error).foregroundStyle(.red).textSelection(.enabled)
            } else if draft.isLinux, let hint = linuxProblem(draft), draft.isoURL != nil {
                Text(hint).font(.caption).foregroundStyle(.secondary)
            }

            HStack {
                if draft.creating { ProgressView().controlSize(.small) }
                Spacer()
                Button("Annuler", role: .cancel) { dismiss() }
                    .keyboardShortcut(.cancelAction)
                Button("Créer") { create() }
                    .keyboardShortcut(.defaultAction)
                    .buttonStyle(.borderedProminent)
                    .disabled(
                        draft.creating || draft.name.trimmingCharacters(in: .whitespaces).isEmpty
                            || (draft.isLinux && linuxProblem(draft) != nil))
            }
        }
        .padding(20)
        .frame(width: 480)
        .fileImporter(isPresented: $draft.importing, allowedContentTypes: isoTypes) { result in
            if case .success(let url) = result {
                draft.isoURL = url
                if draft.isLinux {
                    draft.linuxDistro = LinuxCreation.guessDistro(fromFileName: url.lastPathComponent)
                }
            }
        }
    }

    private func linuxProblem(_ draft: NewVMDraft) -> String? {
        LinuxCreation.problem(
            source: draft.linuxSource, filePath: draft.isoURL?.path, username: draft.linuxUser,
            password: draft.linuxPassword)
    }

    private func makeRequest(_ draft: NewVMDraft) -> CreateVmRequest {
        if draft.isLinux,
            let linux = LinuxCreation.request(
                name: draft.name, source: draft.linuxSource, distro: draft.linuxDistro,
                filePath: draft.isoURL?.path, username: draft.linuxUser,
                password: draft.linuxPassword, cpus: UInt32(draft.cpus),
                memoryMib: UInt64(draft.memoryGiB) * 1024, diskGib: UInt64(draft.diskGiB),
                engine: draft.engine)
        {
            return linux
        }
        return CreateVmRequest(
            name: draft.name,
            isoPath: draft.isoURL?.path,
            cpus: UInt32(draft.cpus),
            memoryMib: UInt64(draft.memoryGiB) * 1024,
            diskGib: UInt64(draft.diskGiB),
            // Secure Boot « si possible » : actif, sous les deux moteurs (QEMU et natif), quand le
            // firmware Ferrovisor est construit (voir docs/phase-13.md).
            secureBoot: true,
            engine: draft.engine,
            unattended: !draft.isLinux && draft.isoURL != nil && draft.unattended,
            linux: draft.isLinux
                ? LinuxCreateRequest(distro: draft.linuxDistro, imagePath: nil, username: nil, password: nil)
                : nil
        )
    }

    private func create() {
        let draft = model.draft
        draft.creating = true
        draft.error = nil
        let request = makeRequest(draft)
        Task {
            do {
                try await model.create(request)
                dismiss()
            } catch {
                draft.error = message(for: error)
            }
            draft.creating = false
        }
    }
}
