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
                        ForEach(linuxSources(), id: \.self) { Text(linuxSourceTitle(source: $0)).tag($0) }
                    }
                    if draft.linuxSource == .catalog {
                        catalogSection(draft)
                    } else {
                        Picker("Distribution", selection: $draft.linuxDistro) {
                            ForEach(linuxDistros(), id: \.id) { Text($0.name).tag($0.id) }
                        }
                    }
                }

                if !(draft.isLinux && draft.linuxSource == .catalog) {
                    LabeledContent(
                        draft.isLinux && draft.linuxSource == .cloudImage ? "Image disque" : "Image ISO"
                    ) {
                        HStack {
                            Text(draft.isoURL?.lastPathComponent ?? String(localized: "Aucune"))
                                .foregroundStyle(.secondary)
                                .lineLimit(1)
                                .truncationMode(.middle)
                            Button("Choisir…") { draft.importing = true }
                        }
                    }
                }

                if draft.isLinux && draft.linuxSource == .iso, let info = draft.isoInspection {
                    Text(info.message)
                        .font(.caption)
                        .foregroundStyle(info.supported ? Color.secondary : Color.orange)
                    if info.supported {
                        Toggle("Installation automatique (mode avancé)", isOn: $draft.linuxUnattended)
                            .disabled(draft.creating)
                    }
                }

                if draft.isLinux && (draft.linuxSource != .iso || draft.unattendedLinux) {
                    TextField("Compte", text: $draft.linuxUser)
                    SecureField("Mot de passe", text: $draft.linuxPassword)
                    Text(
                        draft.linuxSource == .iso
                            ? String(localized: "L'installateur crée le compte, avec la langue, le clavier et l'heure du Mac, sans aucune question (root verrouillé, SSH installé). Le mot de passe n'est jamais enregistré en clair : seule son empreinte est écrite dans le dossier de la VM, effacée à la fin de l'installation.")
                            : String(localized: "Le compte est créé au premier démarrage (cloud-init). Le mot de passe n'est jamais enregistré en clair : seule son empreinte est écrite dans le dossier de la VM.")
                    )
                    .font(.caption).foregroundStyle(.secondary)
                    desktopSection(draft)
                } else if draft.isLinux {
                    Text("L'installateur de la distribution se pilote depuis la fenêtre de la VM.")
                        .font(.caption).foregroundStyle(.secondary)
                }

                if !draft.isLinux && draft.isoURL != nil {
                    VStack(alignment: .leading, spacing: 4) {
                        Toggle("Installation automatique de Windows", isOn: $draft.unattended)
                        Text(
                            draft.unattended
                                ? String(localized: "Windows 11 Pro dans la langue de l'ISO, compte local « ferrovisor » sans mot de passe, outils Ferrovisor installés : rien à faire, la VM redémarre seule sur le bureau (une dizaine de minutes). Activez Windows ensuite avec votre propre clé.")
                                : String(localized: "Vous répondez vous-même aux questions de l'installation de Windows.")
                        )
                        .font(.caption).foregroundStyle(.secondary)
                    }
                }

                if !draft.isLinux && model.gpu3dDefault {
                    VStack(alignment: .leading, spacing: 4) {
                        Toggle("Accélération 3D (expérimental)", isOn: $draft.gpu3d)
                        Text("Activée une fois Windows installé, avec Secure Boot. Un pilote signé par Microsoft et un petit service qui a tous les droits sur la VM sont ajoutés à Windows. Tant que la 3D est active, un instantané se prend VM arrêtée.")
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
                    ForEach(diskChoices(draft), id: \.self) { Text("\($0) Gio").tag($0) }
                }
                .pickerStyle(.segmented)

                Text(
                    model.service.newVMBlockers(makeRequest(draft)).first
                        ?? String(localized: "Moteur : natif (fv-vmm), le seul moteur des nouvelles VM.")
                )
                .font(.caption).foregroundStyle(.secondary)
            }
            .formStyle(.grouped)

            if let error = draft.error {
                Text(error).foregroundStyle(.red).textSelection(.enabled)
            } else if draft.isLinux, let hint = linuxProblem(draft),
                draft.linuxSource == .catalog || draft.isoURL != nil
            {
                Text(hint).font(.caption).foregroundStyle(.secondary)
            }

            HStack {
                if draft.creating, draft.download == nil { ProgressView().controlSize(.small) }
                Spacer()
                if draft.downloadToken != nil {
                    Button("Annuler le téléchargement") { draft.downloadToken?.cancel() }
                }
                Button("Annuler", role: .cancel) {
                    draft.downloadToken?.cancel()
                    dismiss()
                }
                .keyboardShortcut(.cancelAction)
                // La création elle-même ne s'interrompt pas, contrairement au téléchargement.
                .disabled(draft.creating && draft.downloadToken == nil)
                Button(createTitle(draft)) { create() }
                    .keyboardShortcut(.defaultAction)
                    .buttonStyle(.borderedProminent)
                    .disabled(
                        draft.creating || draft.name.trimmingCharacters(in: .whitespaces).isEmpty
                            || (draft.isLinux && linuxProblem(draft) != nil))
            }
        }
        .padding(20)
        .frame(width: 480)
        .interactiveDismissDisabled(draft.creating && draft.downloadToken == nil)
        .task { await model.loadImageCatalog() }
        .onChange(of: draft.catalogId) { _, _ in
            draft.diskGiB = Int(
                imageClampedDisk(wanted: Int64(draft.diskGiB), image: imageById(id: draft.catalogId, list: draft.catalog)))
        }
        .fileImporter(isPresented: $draft.importing, allowedContentTypes: isoTypes) { result in
            if case .success(let url) = result {
                draft.isoURL = url
                draft.isoInspection = nil
                if draft.isLinux {
                    draft.linuxDistro = linuxGuessDistro(fileName: url.lastPathComponent)
                    if draft.linuxSource == .iso {
                        Task {
                            let info = await model.service.inspectIso(url.path)
                            guard draft.isoURL == url else { return }
                            draft.isoInspection = info
                            if info.supported { draft.linuxDistro = info.distro }
                        }
                    }
                }
            }
        }
    }

    private func selectedImage(_ draft: NewVMDraft) -> CatalogImage? {
        imageById(id: draft.catalogId, list: draft.catalog)
    }

    private func diskChoices(_ draft: NewVMDraft) -> [Int] {
        imageDiskChoices(
            image: draft.isLinux && draft.linuxSource == .catalog ? selectedImage(draft) : nil
        ).map { Int($0) }
    }

    private func createTitle(_ draft: NewVMDraft) -> String {
        if draft.isLinux, draft.linuxSource == .catalog, let image = selectedImage(draft),
            imageNeedsDownload(image: image)
        {
            return String(localized: "Télécharger et créer")
        }
        return String(localized: "Créer")
    }

    @ViewBuilder
    private func catalogSection(_ draft: NewVMDraft) -> some View {
        @Bindable var draft = draft
        Picker("Image", selection: $draft.catalogId) {
            ForEach(draft.catalog, id: \.id) { image in
                Label(image.name, systemImage: imageSymbol(distro: image.distro))
                    .tag(Optional(image.id))
            }
        }
        .disabled(draft.creating)
        if let image = selectedImage(draft) {
            VStack(alignment: .leading, spacing: 4) {
                Text(imageStatusLine(image: image)).font(.caption)
                ForEach(imageNotes(image: image), id: \.self) { note in
                    Text(note).font(.caption).foregroundStyle(.secondary)
                }
                if image.state != .absent, !draft.creating {
                    Button("Retirer du cache", role: .destructive) {
                        Task { await model.removeCachedImage(image.id) }
                    }
                    .controlSize(.small)
                }
            }
        }
        if let d = draft.download {
            VStack(alignment: .leading, spacing: 4) {
                if let f = d.fraction { ProgressView(value: f) } else { ProgressView() }
                Text(d.line).font(.caption).foregroundStyle(.secondary)
            }
        }
    }

    /// Distribution effective : celle de l'image du catalogue, sinon celle du sélecteur.
    private func effectiveDistro(_ draft: NewVMDraft) -> String {
        draft.linuxSource == .catalog ? (selectedImage(draft)?.distro ?? draft.linuxDistro) : draft.linuxDistro
    }

    @ViewBuilder
    private func desktopSection(_ draft: NewVMDraft) -> some View {
        @Bindable var draft = draft
        let distro = effectiveDistro(draft)
        if linuxDesktopOffered(
            source: draft.linuxSource, distro: distro, unattended: draft.unattendedLinux),
            let name = linuxDefaultDesktopName(distro: distro)
        {
            Toggle("Installer le bureau \(name)", isOn: $draft.linuxDesktop)
                .disabled(draft.creating)
            if draft.linuxDesktop {
                Toggle("Ouvrir la session automatiquement", isOn: $draft.linuxAutologin)
                    .disabled(draft.creating)
                Text(LinuxDesktopLogic.hint(distro: distro, memoryMib: UInt64(draft.memoryGiB) * 1024))
                    .font(.caption).foregroundStyle(.secondary)
            } else {
                Text("Sans bureau, la VM reste en ligne de commande (console série et SSH).")
                    .font(.caption).foregroundStyle(.secondary)
            }
        }
    }

    private func linuxProblem(_ draft: NewVMDraft) -> String? {
        linuxCreationProblem(
            source: draft.linuxSource, filePath: draft.isoURL?.path, username: draft.linuxUser,
            password: draft.linuxPassword,
            catalogImage: draft.linuxSource == .catalog ? selectedImage(draft) : nil,
            desktop: draft.linuxDesktop, diskGib: UInt64(draft.diskGiB),
            memoryMib: UInt64(draft.memoryGiB) * 1024, unattended: draft.unattendedLinux,
            distro: draft.linuxDistro)
    }

    private func makeRequest(_ draft: NewVMDraft) -> CreateVmRequest {
        if draft.isLinux,
            let linux = linuxCreationRequest(
                name: draft.name, source: draft.linuxSource, distro: draft.linuxDistro,
                filePath: draft.isoURL?.path, username: draft.linuxUser,
                password: draft.linuxPassword, cpus: UInt32(draft.cpus),
                memoryMib: UInt64(draft.memoryGiB) * 1024, diskGib: UInt64(draft.diskGiB),
                catalogImage: draft.linuxSource == .catalog ? selectedImage(draft) : nil,
                desktop: draft.linuxDesktop, autologin: draft.linuxAutologin,
                unattended: draft.unattendedLinux)
        {
            return linux
        }
        return CreateVmRequest(
            name: draft.name,
            isoPath: draft.isoURL?.path,
            cpus: UInt32(draft.cpus),
            memoryMib: UInt64(draft.memoryGiB) * 1024,
            diskGib: UInt64(draft.diskGiB),
            // Secure Boot « si possible » : actif quand le
            // firmware Ferrovisor est construit (voir docs/phase-13.md).
            secureBoot: true,
            unattended: !draft.isLinux && draft.isoURL != nil && draft.unattended,
            gpu3d: !draft.isLinux && draft.gpu3d,
            linux: draft.isLinux
                ? LinuxCreateRequest(
                    distro: draft.linuxDistro, imagePath: nil, catalogId: nil, username: nil,
                    password: nil, desktop: "none", noAutologin: false,
                    locale: nil, timezone: nil, keyboard: nil, noRegional: true)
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
                // Image du catalogue : téléchargée et vérifiée d'abord (annulable, reprenable).
                if draft.isLinux, draft.linuxSource == .catalog, let image = selectedImage(draft),
                    imageNeedsDownload(image: image)
                {
                    try await model.downloadImage(image.id)
                }
                try await model.create(request)
                dismiss()
            } catch FvError.Cancelled {
                draft.error = String(localized: "Téléchargement annulé : il reprendra où il s'est arrêté.")
                await model.loadImageCatalog()
            } catch {
                draft.error = message(for: error)
                await model.loadImageCatalog()
            }
            draft.creating = false
        }
    }
}
