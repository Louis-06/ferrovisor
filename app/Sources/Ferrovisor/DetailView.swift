import FerrovisorKit
import SwiftUI

struct DetailView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openWindow) private var openWindow
    let vm: VmInfo
    @State private var confirmingDriverInstall = false
    @State private var confirmingGpuDisable = false
    @State private var confirmingRevert = false
    @State private var confirmingDiscard = false

    private var busyLabel: String? { model.pending[vm.name] }
    /// Opération en cours, ou étape de l'installation automatique de Windows.
    private var bannerLabel: String? { busyLabel ?? InstallProgress.label(vm.installPhase) }
    /// Ancien disque conservé par une conversion de moteur, s'il y en a un.
    private var backup: ConversionBackupInfo? { model.conversionBackups[vm.name] ?? nil }
    private var isStopped: Bool { vm.state == .stopped }
    private var isRunning: Bool { vm.state == .running }
    private var hasAppDisplay: Bool { vm.displayFrontend == .app }

    var body: some View {
        @Bindable var model = model
        return ScrollView {
            VStack(alignment: .leading, spacing: 20) {
                header
                if let label = bannerLabel {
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
            row("Moteur", EngineSummary.engine(native: vm.engineNative))
            if let b = backup { row("Conversion", EngineSummary.backupLine(b)) }
            row("Écran", EngineSummary.display(appWindow: hasAppDisplay, native: vm.engineNative))
            row(
                "Clavier",
                vm.keyboardMode == .translate
                    ? "Traduction des caractères (Windows Français)" : "Positions physiques")
            row("ISO attachée", vm.installIso.map { URL(fileURLWithPath: $0).lastPathComponent } ?? "Aucune")
            row("Outils Ferrovisor", vm.toolsAttached ? "Média attaché (lecteur FV_TOOLS)" : "Non attaché")
            row("Firmware", firmwareText)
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

    /// « Ferrovisor (edk2-stable…) · Secure Boot actif » ou « EDK2 de Homebrew · Secure Boot inactif ».
    private var firmwareText: String {
        let sb = model.secureBoot[vm.name]
        return EngineSummary.firmware(
            native: vm.engineNative, firmwareFerrovisor: vm.firmwareFerrovisor,
            version: sb?.firmwareVersion, secureBootConfigured: vm.secureBoot,
            secureBootEffective: sb?.effective)
    }

    /// Section « Secure Boot » : firmware Ferrovisor, clés PK/KEK/db enrôlées. Incompatible avec la 3D
    /// (le pilote 3D est signé par un certificat de test : mode test de Windows requis).
    private func secureBootSection(idle: Bool) -> some View {
        let info = model.secureBoot[vm.name]
        let missingFirmware = info.map { !$0.firmwareAvailable } ?? false
        return VStack(alignment: .leading, spacing: 6) {
            Text("Secure Boot").font(.headline)
            Toggle(
                "Démarrage sécurisé (Secure Boot)",
                isOn: Binding(
                    get: { vm.secureBoot },
                    set: { on in Task { await model.setSecureBoot(vm.name, on) } })
            )
            .disabled(!idle || !isStopped || (missingFirmware && !vm.secureBoot) || (vm.displayGpu3d && !vm.secureBoot))
            .help("VM arrêtée. Bascule sur le firmware Ferrovisor et enrôle les clés (Ferrovisor + Microsoft).")
            Text(
                "Windows vérifie les signatures du chargeur de démarrage. Les clés sont propres à "
                    + "Ferrovisor (PK, KEK) ; les certificats officiels de Microsoft sont enrôlés dans KEK et db. "
                    + "Incompatible avec la 3D expérimentale (mode test de Windows)."
            )
            .font(.callout).foregroundStyle(.secondary)
            if missingFirmware {
                Label(
                    "Firmware Ferrovisor non construit : scripts/build-firmware.sh", systemImage: "exclamationmark.triangle"
                ).foregroundStyle(.orange)
            }
            if vm.displayGpu3d && !vm.secureBoot {
                Label("La 3D est activée : désactivez-la pour utiliser Secure Boot.", systemImage: "info.circle")
                    .foregroundStyle(.secondary)
            }
            if let info, !info.certificates.isEmpty {
                DisclosureGroup("Certificats enrôlés (\(info.certificates.count))") {
                    VStack(alignment: .leading, spacing: 2) {
                        ForEach(info.certificates, id: \.self) { Text($0).font(.callout) }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
            }
            ForEach(info?.notes ?? [], id: \.self) { n in
                Label(n, systemImage: "exclamationmark.triangle").foregroundStyle(.orange)
            }
        }
        .task(id: "\(vm.name)-\(vm.state)-\(vm.secureBoot)") { await model.refreshSecureBoot(vm.name) }
    }

    private var agentText: String {
        guard isRunning else { return "VM arrêtée" }
        return model.agents[vm.name]?.statusText ?? "non connecté"
    }

    /// Section « Accélération 3D (expérimental) » : QEMU 3D (Venus/Vulkan et D3D11 par Neptune),
    /// pilote viogpu3d dans Windows.
    private func gpu3d(idle: Bool) -> some View {
        let agent = model.agents[vm.name]
        let connected = isRunning && agent?.isConnected == true
        let unavailable = model.gpu3dUnavailableReason
        return VStack(alignment: .leading, spacing: 6) {
            Text("Accélération 3D (expérimental)").font(.headline)
            Toggle(
                "Activer l'accélération 3D",
                isOn: Binding(
                    get: { vm.displayGpu3d },
                    set: { on in
                        if on { Task { await model.setGpu3d(vm.name, true) } }
                        else if vm.gpuDriverInstalled { confirmingGpuDisable = true }
                        else { Task { await model.setGpu3d(vm.name, false) } }
                    })
            )
            .disabled(!idle || !isStopped && !vm.displayGpu3d || (unavailable != nil && !vm.displayGpu3d))
            .help("Réglage à modifier VM arrêtée ; effectif au prochain démarrage")
            Text(
                "Vulkan et Direct3D 11 accélérés par le GPU du Mac. Nécessite le pilote 3D dans Windows "
                    + "et le mode test de Windows (signature de pilotes de test) ; Secure Boot doit être "
                    + "désactivé (Windows refuse les pilotes non signés par Microsoft quand il est actif). "
                    + "Fonctionnalité expérimentale."
            )
            .font(.callout).foregroundStyle(.secondary)
            if let reason = unavailable {
                Label(reason, systemImage: "exclamationmark.triangle").foregroundStyle(.orange)
            }
            if vm.displayGpu3d {
                Text(vm.gpuDriverInstalled ? "Pilote 3D : installé dans Windows" : "Pilote 3D : non installé")
                    .foregroundStyle(.secondary)
                HStack(spacing: 12) {
                    Button {
                        confirmingDriverInstall = true
                    } label: {
                        Label(vm.gpuDriverInstalled ? "Réinstaller le pilote 3D" : "Installer le pilote 3D", systemImage: "square.and.arrow.down")
                    }
                    .disabled(!idle || !connected)
                    .help("VM démarrée avec l'agent connecté ; Windows redémarre ensuite")
                    Button {
                        confirmingGpuDisable = true
                    } label: {
                        Label("Désinstaller le pilote 3D", systemImage: "trash")
                    }
                    .disabled(!idle || !connected || !vm.gpuDriverInstalled)
                }
                if !connected {
                    Text("Démarrez la VM et attendez l'agent pour installer ou désinstaller le pilote.")
                        .font(.callout).foregroundStyle(.secondary)
                }
                if let m = model.gpuDriverMessage[vm.name] {
                    Text(m).font(.callout).foregroundStyle(.secondary).textSelection(.enabled)
                }
            }
        }
        .confirmationDialog(
            "Installer le pilote 3D dans « \(vm.name) » ?", isPresented: $confirmingDriverInstall,
            titleVisibility: .visible
        ) {
            Button("Activer le mode test et installer") {
                Task { await model.installGpuDriver(vm.name, testsigning: true) }
            }
        } message: {
            Text(
                "Le pilote est signé par un certificat de test : Windows doit passer en mode test "
                    + "(filigrane « Mode test » sur le bureau, signature de pilotes moins stricte). "
                    + "Le certificat sera ajouté aux autorités de confiance de Windows et la VM "
                    + "redémarrera. Secure Boot doit être désactivé dans la VM.")
        }
        .confirmationDialog(
            "Revenir à l'affichage 2D ?", isPresented: $confirmingGpuDisable, titleVisibility: .visible
        ) {
            Button("Désinstaller le pilote et revenir au 2D") {
                Task { await model.disableGpu3d(vm.name) }
            }
        } message: {
            Text(
                vm.gpuDriverInstalled
                    ? "Le pilote 3D sera désinstallé de Windows (la VM doit tourner avec l'agent connecté), "
                        + "puis Windows s'arrêtera et la VM repassera en 2D. Sans cela, l'écran resterait noir "
                        + "(erreur 43)."
                    : "La VM repassera en affichage 2D au prochain démarrage.")
        }
    }

    /// Section « Moteur » : conversion explicite QEMU ↔ natif, validation ou annulation.
    private func engineSection(idle: Bool) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            Text("Moteur").font(.headline)
            Text(
                "Une VM ne change jamais de moteur toute seule. La conversion réécrit le disque (VM arrêtée) "
                    + "et garde l'ancien jusqu'à votre validation."
            )
            .font(.callout).foregroundStyle(.secondary)
            HStack(spacing: 12) {
                Button {
                    Task { await model.startConvert(vm.name) }
                } label: {
                    Label(EngineSummary.convertButtonTitle(native: vm.engineNative), systemImage: "arrow.left.arrow.right")
                }
                .help("VM arrêtée ; l'ancien disque est conservé jusqu'à validation")
                .disabled(!idle || !isStopped || backup != nil)
                if let b = backup {
                    Button {
                        confirmingDiscard = true
                    } label: {
                        Label("Valider la conversion", systemImage: "checkmark.circle")
                    }
                    .disabled(!idle || !isStopped || !b.complete)
                    Button(role: .destructive) {
                        confirmingRevert = true
                    } label: {
                        Label("Annuler la conversion", systemImage: "arrow.uturn.backward")
                    }
                    .disabled(!idle || !isStopped)
                }
            }
        }
        .task(id: "\(vm.name)-\(vm.state)-\(vm.engineNative)-\(vm.hasConversionBackup)") {
            await model.refreshConversionBackup(vm.name)
        }
        .confirmationDialog(
            "Annuler la conversion de « \(vm.name) » ?", isPresented: $confirmingRevert,
            titleVisibility: .visible
        ) {
            Button("Annuler la conversion", role: .destructive) {
                Task { await model.revertConversion(vm.name) }
            }
        } message: {
            Text(EngineSummary.revertMessage)
        }
        .confirmationDialog(
            "Valider la conversion de « \(vm.name) » ?", isPresented: $confirmingDiscard,
            titleVisibility: .visible
        ) {
            Button("Supprimer l'ancien disque", role: .destructive) {
                Task { await model.discardConversionBackup(vm.name) }
            }
        } message: {
            Text(backup.map(EngineSummary.discardMessage) ?? "")
        }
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
                .disabled(!idle || vm.toolsAttached || InstallProgress.locksToolsMedia(vm.installPhase))

                Button {
                    Task { await model.detachTools(vm.name) }
                } label: {
                    Label("Retirer le média des outils", systemImage: "eject")
                }
                .disabled(!idle || !vm.toolsAttached || InstallProgress.locksToolsMedia(vm.installPhase))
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

            engineSection(idle: idle)
            secureBootSection(idle: idle)
            gpu3d(idle: idle)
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
