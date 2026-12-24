import AppKit
import FerrovisorKit
import SwiftUI

/// Onglets de la fiche d'une VM. Seul l'onglet affiché existe : ses relevés périodiques s'arrêtent
/// dès qu'on le quitte.
enum DetailTab: String, CaseIterable {
    case summary = "Résumé"
    case display = "Écran et son"
    case network = "Réseau"
    case sharing = "Partage"
    case advanced = "Avancé"

    /// Titre de l'onglet dans la langue affichée (`rawValue` sert d'identifiant).
    var label: String {
        switch self {
        case .summary: String(localized: "Résumé")
        case .display: String(localized: "Écran et son")
        case .network: String(localized: "Réseau")
        case .sharing: String(localized: "Partage")
        case .advanced: String(localized: "Avancé")
        }
    }

    var icon: String {
        switch self {
        case .summary: "info.circle"
        case .display: "display"
        case .network: "network"
        case .sharing: "folder"
        case .advanced: "gearshape"
        }
    }
}

struct DetailView: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openWindow) private var openWindow
    let vm: VmInfo
    @State private var confirmingDriverInstall = false
    @State private var confirmingGpuDisable = false
    @State private var confirmingSecureBootCut = false
    @State private var confirmingForceStop = false
    @State private var editingHardware = false
    @State private var confirmingReinstall = false
    @State private var confirmingManualInstall = false

    private var busyLabel: String? { model.pending[vm.name] }
    private var idle: Bool { busyLabel == nil }
    /// Opération en cours, ou étape de l'installation automatique de Windows.
    private var bannerLabel: String? {
        busyLabel ?? InstallProgress.label(vm.installPhase, detail: vm.installDetail) ?? vm.gpu3dLabel
    }
    /// Arrêtée et modifiable : le matériel d'une VM suspendue est celui de sa mémoire.
    private var isStopped: Bool { vm.state == .stopped && !vm.suspended }
    private var isRunning: Bool { vm.state == .running }

    var body: some View {
        VStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 14) {
                header
                if !vm.engineNative { legacyBanner }
                if let stop = UnexpectedStop.notice(for: vm) {
                    unexpectedStopBanner(stop)
                }
                if let label = bannerLabel { progressBanner(label) }
                tabBar
            }
            .padding(.horizontal, 20)
            .padding(.top, 16)
            .padding(.bottom, 12)
            Divider()
            Form { tabContent }
                .formStyle(.grouped)
                .lineLimit(1)
                // Une fiche neuve par VM et par onglet : saisies et défilement ne passent pas de l'une à l'autre.
                .id("\(vm.name)-\(model.detailTab.rawValue)")
        }
        .task(id: "\(vm.name)-\(vm.state)-\(vm.secureBoot)") { await model.refreshSecureBoot(vm.name) }
        .task(id: "nics-\(vm.name)-\(vm.state)") {
            await model.loadNetworks()
            await model.loadNics(vm.name)
        }
        .modifier(MachineDialogs(vm: vm, confirmingForceStop: $confirmingForceStop))
        .modifier(Gpu3dDialogs(
            vm: vm, confirmingSecureBootCut: $confirmingSecureBootCut,
            confirmingDriverInstall: $confirmingDriverInstall, confirmingGpuDisable: $confirmingGpuDisable))
    }

    // MARK: En-tête

    private var header: some View {
        HStack(spacing: 14) {
            VmIcon(vm: vm, size: 44)
            VStack(alignment: .leading, spacing: 3) {
                Text(vm.name).font(.title2.bold()).lineLimit(1).truncationMode(.middle)
                HStack(spacing: 6) {
                    Circle().fill(vm.stateColor).frame(width: 8, height: 8)
                    Text(vm.stateLabel).foregroundStyle(.secondary).lineLimit(1)
                }
            }
            Spacer(minLength: 12)
            mainButtons
        }
    }

    /// Une seule action mise en avant selon l'état : démarrer, ou revenir à l'écran.
    private var mainButtons: some View {
        HStack(spacing: 8) {
            if isRunning || vm.state == .stopping {
                Menu {
                    PowerMenu(vm: vm, model: model)
                    Divider()
                    Button("Forcer l'arrêt…", role: .destructive) { confirmingForceStop = true }
                } label: {
                    Label("Arrêter", systemImage: "stop.fill")
                } primaryAction: {
                    Task { await model.stop(vm.name, force: false) }
                }
                .help("Éteindre la VM proprement ; la flèche propose la pause, la suspension et l'arrêt forcé")
                .disabled(!idle || !isRunning)
                if vm.paused {
                    Button {
                        Task { await model.unpause(vm.name) }
                    } label: {
                        Label("Reprendre", systemImage: "play.fill")
                    }
                    .disabled(!idle)
                }
                Button {
                    openWindow(id: "display", value: vm.name)
                } label: {
                    Label("Afficher l'écran", systemImage: "display")
                }
                .buttonStyle(.borderedProminent)
                .help("Ouvrir la fenêtre de l'écran de la VM")
                .disabled(!isRunning)
            } else {
                Button {
                    Task {
                        if await model.start(vm.name) { openWindow(id: "display", value: vm.name) }
                    }
                } label: {
                    Label(vm.startLabel, systemImage: "play.fill")
                }
                .buttonStyle(.borderedProminent)
                .help(
                    vm.engineNative
                        ? (vm.suspended ? "Reprendre la VM où elle en était" : "Démarrer la VM")
                        : "VM de l'ancien moteur : elle ne démarre plus"
                )
                .disabled(!idle || vm.state != .stopped || !vm.engineNative)
            }
        }
        .controlSize(.large)
        .labelStyle(.titleAndIcon)
        .fixedSize()
    }

    private var tabBar: some View {
        @Bindable var model = model
        return Picker("Rubrique", selection: $model.detailTab) {
            ForEach(DetailTab.allCases, id: \.self) { Text($0.label).tag($0) }
        }
        .pickerStyle(.segmented)
        .labelsHidden()
        // ⌘1 à ⌘5, seulement quand cette fenêtre est active (jamais pris à l'écran d'une VM).
        .background {
            ForEach(Array(DetailTab.allCases.enumerated()), id: \.element) { i, tab in
                Button(tab.label) { model.detailTab = tab }
                    .keyboardShortcut(KeyEquivalent(Character("\(i + 1)")), modifiers: .command)
            }
            .opacity(0)
            .accessibilityHidden(true)
        }
    }

    private func progressBanner(_ label: String) -> some View {
        let recovery = InstallProgress.needsRecovery(vm.installPhase) && idle
        return HStack(spacing: 10) {
            if recovery {
                Image(systemName: "exclamationmark.triangle.fill").foregroundStyle(.orange)
            } else if let f = model.progress[vm.name] {
                ProgressView(value: f).frame(width: 140)
            } else {
                ProgressView().controlSize(.small)
            }
            Text(label)
            if recovery {
                Spacer()
                Button("Réinstaller depuis le début") { confirmingReinstall = true }
                Button("Installer à la main") { confirmingManualInstall = true }
            }
        }
        .padding(10)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(.quaternary, in: RoundedRectangle(cornerRadius: 8))
        .confirmationDialog(
            "Réinstaller « \(vm.name) » depuis le début ?", isPresented: $confirmingReinstall,
            titleVisibility: .visible
        ) {
            Button("Réinstaller depuis le début", role: .destructive) {
                Task { await model.retryInstall(vm.name) }
            }
        } message: {
            Text(InstallProgress.eraseWarning)
        }
        .confirmationDialog(
            "Installer « \(vm.name) » à la main ?", isPresented: $confirmingManualInstall,
            titleVisibility: .visible
        ) {
            Button("Effacer le disque et installer à la main", role: .destructive) {
                Task { await model.revertInstallToManual(vm.name) }
            }
        } message: {
            Text(InstallProgress.eraseWarning)
        }
    }

    /// VM de l'ancien moteur : ne démarre plus (jamais de repli). La conversion n'existe plus que
    /// dans la version 1.0.0-alpha.1, que le bandeau indique.
    private var legacyBanner: some View {
        VStack(alignment: .leading, spacing: 8) {
            Label("Ancien moteur", systemImage: "exclamationmark.triangle")
                .font(.headline).foregroundStyle(.orange)
            Text(engineLegacyBanner(vm: vm.name)).font(.callout).textSelection(.enabled)
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(.orange.opacity(0.12), in: RoundedRectangle(cornerRadius: 8))
    }

    /// Plantage du moteur : message, dernière ligne d'erreur et accès au journal.
    private func unexpectedStopBanner(_ stop: UnexpectedStop.Notice) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            Label(stop.title, systemImage: "exclamationmark.triangle.fill")
                .font(.headline).foregroundStyle(.orange)
            Text(stop.detail).font(.callout.monospaced()).textSelection(.enabled)
            HStack(spacing: 12) {
                Button {
                    NSWorkspace.shared.activateFileViewerSelecting([stop.log])
                } label: {
                    Label("Afficher le journal dans le Finder", systemImage: "folder")
                }
                Button {
                    if let console = NSWorkspace.shared.urlForApplication(
                        withBundleIdentifier: "com.apple.Console")
                    {
                        NSWorkspace.shared.open(
                            [stop.log], withApplicationAt: console,
                            configuration: NSWorkspace.OpenConfiguration())
                    } else {
                        NSWorkspace.shared.open(stop.log)
                    }
                } label: {
                    Label("Ouvrir dans Console", systemImage: "doc.text.magnifyingglass")
                }
            }
        }
        .padding(12)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(.orange.opacity(0.12), in: RoundedRectangle(cornerRadius: 8))
    }

    // MARK: Onglets

    @ViewBuilder private var tabContent: some View {
        switch model.detailTab {
        case .summary: summaryTab
        case .display:
            DisplaySettingsSection(vm: vm, idle: idle)
            if vm.isLinux { linuxGpu3d(idle: idle) } else { gpu3d(idle: idle) }
            audioSection
            UsbSection(vm: vm, model: model, editable: idle && isStopped)
            if vm.isLinux { nestedSection }
        case .network:
            networkSection(idle: idle)
                .modifier(NetworkTasks(vm: vm))
            TunnelsSection(
                vm: vm.name, running: isRunning,
                hasNics: !(model.networkUI.nics[vm.name] ?? []).isEmpty)
        case .sharing:
            clipboardSection
            sharing(idle: idle)
            if vm.isLinux { guestFiles }
        case .advanced:
            secureBootSection(idle: idle)
            technicalSection
        }
    }

    @ViewBuilder private var summaryTab: some View {
        Section("Machine") {
            row(String(localized: "Système"), vm.linuxDistro.map { "Linux · \($0)" } ?? vm.os)
            row(String(localized: "Processeur"), String(localized: "\(Int(vm.cpus)) cœurs"))
            row(String(localized: "Mémoire"), String(localized: "\(String(vm.memoryMib / 1024)) Gio"))
            row(String(localized: "Disque"), String(localized: "\(String(vm.diskGib)) Gio"))
            if let reason = vm.diskGrowError {
                Text("Espace ajouté au disque pas encore utilisable : \(reason)")
                    .font(.callout).foregroundStyle(.orange)
            } else if vm.diskGrowPending {
                Text("L'espace ajouté au disque sera donné au système au prochain démarrage.")
                    .font(.callout).foregroundStyle(.secondary)
            }
            LabeledContent("Matériel") {
                Button("Modifier…") { editingHardware = true }
                    .help("Processeurs, mémoire et disque (VM arrêtée)")
                    .disabled(!idle || !isStopped || !vm.engineNative)
            }
            .sheet(isPresented: $editingHardware) { HardwareSheet(vm: vm) }
            Toggle(
                "Démarrer à l'ouverture de session",
                isOn: Binding(
                    get: { vm.startAtLogin },
                    set: { on in Task { await model.setStartAtLogin(vm.name, on) } })
            )
            .help("Ferrovisor s'ouvre avec votre session et démarre cette VM")
            .disabled(!vm.engineNative)
            if isRunning, !addresses.isEmpty { row(String(localized: "Adresse IP"), addresses.joined(separator: ", ")) }
        }
        Section("État") {
            row(String(localized: "Agent Ferrovisor"), agentText)
            if vm.isLinux, let g = linuxDetails {
                row(String(localized: "Distribution"), String(localized: "\(g.distro) · noyau \(g.kernel)"))
                row(String(localized: "Nom d'hôte"), g.hostname)
            }
            if vm.isLinux, isRunning, model.agents[vm.name]?.info != nil {
                ForEach(
                    LinuxDesktopLogic.lines(
                        session: linuxDetails?.session, clipboardSharing: vm.clipboardSharing,
                        desktopRequested: vm.linuxDesktop),
                    id: \.label
                ) { line in
                    row(line.label, line.text, tone: line.tone)
                }
            } else if vm.isLinux, let d = vm.linuxDesktop {
                row(String(localized: "Bureau"), String(localized: "\(d == "xfce" ? "Xfce" : "GNOME") (installé au premier démarrage)"))
            }
        }
        if vm.installIso != nil || !vm.isLinux { mediaSection }
        Section("Sauvegarde et copie") {
            LabeledContent("Instantanés") {
                Button("Gérer…") { openWindow(id: "snapshots", value: vm.name) }
                    .help("Prendre un instantané, revenir à un état précédent")
            }
            LabeledContent("Copie de la machine") {
                Button("Cloner…") { model.cloneUI.start(source: vm.name, existing: model.vms.map(\.name)) }
                    .help("Copie instantanée de la VM (arrêtée)")
                    .disabled(!idle || !isStopped)
            }
        }
        Section {
            HStack {
                Button("Afficher dans le Finder") { model.revealInFinder(vm.name) }
                Spacer()
                Button("Supprimer…", role: .destructive) { model.confirmingDelete = true }
                    .help("VM arrêtée seulement")
                    .disabled(!idle || vm.state != .stopped)
            }
        }
    }

    /// ISO d'installation et, sous Windows, média des pilotes et de l'agent.
    private var mediaSection: some View {
        Section("Médias") {
            if let iso = vm.installIso {
                LabeledContent("Image ISO") {
                    HStack {
                        Text(URL(fileURLWithPath: iso).lastPathComponent).truncationMode(.middle)
                        Button("Éjecter") { Task { await model.eject(vm.name) } }
                            .help("VM arrêtée seulement")
                            .disabled(!idle || !isStopped)
                    }
                }
            }
            if !vm.isLinux {
                let locked = InstallProgress.locksToolsMedia(vm.installPhase)
                LabeledContent("Outils Ferrovisor") {
                    if vm.toolsAttached {
                        Button("Retirer le média") { Task { await model.detachTools(vm.name) } }
                            .disabled(!idle || locked)
                    } else {
                        Button("Installer…") { Task { await model.attachTools(vm.name) } }
                            .help("Attache le média FV_TOOLS (pilotes réseau et virtio), même VM en cours")
                            .disabled(!idle || locked)
                    }
                }
                if vm.toolsAttached || model.toolsHint[vm.name] != nil {
                    Text(AppModel.toolsHintText).font(.callout).foregroundStyle(.secondary).fullText()
                }
            }
        }
    }

    /// Carte son : matériel de la VM, donc modifiable seulement VM arrêtée.
    private var audioSection: some View {
        Section("Son") {
            Toggle(
                "Haut-parleurs du Mac",
                isOn: Binding(
                    get: { vm.audio },
                    set: { on in Task { await model.setAudio(vm.name, on) } })
            )
            .disabled(!idle || !isStopped)
            Toggle(
                "Micro du Mac",
                isOn: Binding(
                    get: { vm.mic },
                    set: { on in Task { await model.setMic(vm.name, on) } })
            )
            .disabled(!idle || !isStopped)
            .help("La VM entend le micro du Mac seulement quand un de ses programmes enregistre.")
            if !isStopped {
                Text("Modifiable VM arrêtée.").font(.callout).foregroundStyle(.secondary)
            }
        }
    }

    /// Virtualisation imbriquée : Linux seulement (le firmware ne démarre pas encore Windows ainsi).
    private var nestedSection: some View {
        Section("Virtualisation") {
            Toggle(
                "Permettre des VM dans cette VM (expérimental)",
                isOn: Binding(
                    get: { vm.nested },
                    set: { on in Task { await model.setNested(vm.name, on) } })
            )
            .disabled(!idle || !isStopped)
            Text("Pour KVM. Demande une puce M3 ou plus récente. La VM ne peut alors plus être suspendue.")
                .font(.callout).foregroundStyle(.secondary).fullText()
        }
    }

    private var clipboardSection: some View {
        Section("Presse-papiers") {
            Toggle(
                "Partager le presse-papiers",
                isOn: Binding(
                    get: { vm.clipboardSharing },
                    set: { on in Task { await model.setClipboardSharing(vm.name, on) } })
            )
            .help("Copier-coller entre le Mac et la VM (nécessite l'agent Ferrovisor)")
        }
    }

    private var technicalSection: some View {
        Section("Détails techniques") {
            row(String(localized: "Moteur"), engineLabel(native: vm.engineNative))
            row(String(localized: "Firmware"), firmwareText)
            row(
                String(localized: "Clavier"),
                vm.keyboardMode == .translate
                    ? (vm.isLinux
                        ? String(localized: "Traduction des caractères")
                        : String(localized: "Traduction des caractères (Windows Français)"))
                    : String(localized: "Positions physiques"))
            ForEach(linuxDetails?.interfaces ?? [], id: \.name) { n in
                row(String(localized: "Carte \(n.name)"), (n.ipv4 + n.ipv6).joined(separator: ", "))
            }
            row(String(localized: "Identifiant"), vm.id)
        }
    }

    /// Adresses des cartes de la VM, telles que le réseau de Ferrovisor les a distribuées.
    private var addresses: [String] {
        (model.networkUI.nics[vm.name] ?? []).compactMap(\.ip).filter { !$0.isEmpty }
    }

    /// « Ferrovisor (edk2-stable…) · Secure Boot actif » ou « EDK2 de Homebrew · Secure Boot inactif ».
    private var firmwareText: String {
        let sb = model.secureBoot[vm.name]
        return engineFirmware(
            native: vm.engineNative, firmwareFerrovisor: vm.firmwareFerrovisor,
            version: sb?.firmwareVersion, secureBootConfigured: vm.secureBoot,
            secureBootEffective: sb?.effective)
    }

    /// Section « Secure Boot » : firmware Ferrovisor, clés PK/KEK/db enrôlées. Incompatible avec la 3D
    /// (le pilote 3D est signé par un certificat de test : mode test de Windows requis).
    private func secureBootSection(idle: Bool) -> some View {
        let info = model.secureBoot[vm.name]
        // Pilote 3D signé par notre certificat de test seulement.
        let gpu3dBlocks = vm.displayGpu3d && !vm.isLinux && !vm.gpuDriverSigned
        let missingFirmware = info.map { !$0.firmwareAvailable } ?? false
        return Section("Secure Boot") {
            Toggle(
                "Démarrage sécurisé (Secure Boot)",
                isOn: Binding(
                    get: { vm.secureBoot },
                    set: { on in Task { await model.setSecureBoot(vm.name, on) } })
            )
            .disabled(!idle || !isStopped || (missingFirmware && !vm.secureBoot) || (gpu3dBlocks && !vm.secureBoot))
            .help("VM arrêtée. Bascule sur le firmware Ferrovisor et enrôle les clés (Ferrovisor + Microsoft).")
            Text(
                String(localized: "Le firmware vérifie les signatures du chargeur de démarrage. Les clés sont propres à Ferrovisor (PK, KEK) ; les certificats officiels de Microsoft sont enrôlés dans KEK et db.")
                    + (vm.isLinux || vm.gpuDriverSigned ? "" : String(localized: " Incompatible avec la 3D expérimentale (mode test de Windows)."))
            )
            .font(.callout).foregroundStyle(.secondary).fullText()
            if missingFirmware {
                Label(
                    "Firmware Ferrovisor non construit : scripts/build-firmware.sh", systemImage: "exclamationmark.triangle"
                ).foregroundStyle(.orange)
            }
            if gpu3dBlocks && !vm.secureBoot {
                Label("La 3D est activée : désactivez-la pour utiliser Secure Boot.", systemImage: "info.circle")
                    .foregroundStyle(.secondary).fullText()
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
    }

    private var linuxDetails: GuestDetails? {
        isRunning ? model.agents[vm.name]?.details : nil
    }

    private var agentText: String {
        guard isRunning else { return String(localized: "VM arrêtée") }
        return model.agents[vm.name]?.statusText ?? String(localized: "non connecté")
    }

    /// Section « Accélération 3D (expérimental) » d'une VM Linux (étape 20c) : un interrupteur, VM
    /// arrêtée, effet au prochain démarrage. Aucun pilote ni Secure Boot à toucher : OpenGL par le
    /// moteur virgl de l'hôte (OpenGL 4.1 de macOS, sur Metal), Vulkan par Venus (noyau invité 7.2 ou
    /// plus récent). Texte honnête : expérimental, pas d'instantané avec la mémoire, désactivé par défaut.
    private func linuxGpu3d(idle: Bool) -> some View {
        let unavailable = model.gpu3dLinuxUnavailableReason
        return Section("Accélération 3D (expérimental)") {
            Toggle(
                "Activer l'accélération 3D",
                isOn: Binding(
                    get: { vm.displayGpu3d },
                    set: { on in Task { await model.setLinuxGpu3d(vm.name, on) } })
            )
            .disabled(!idle || !isStopped || (unavailable != nil && !vm.displayGpu3d))
            .help("VM arrêtée pour le changer ; pris en compte au prochain démarrage.")
            Text(
                String(localized: "OpenGL 4.1 accéléré par le GPU du Mac (virgl) et Vulkan (Venus, noyau invité 7.2 ou plus récent). Fonctionnalité expérimentale : le rendu est traduit puis exécuté dans le processus de la VM sur l'OpenGL d'Apple ; les instantanés avec la mémoire ne sont pas pris en charge en 3D ; désactivée par défaut. Aucun pilote à installer.")
            )
            .font(.callout).foregroundStyle(.secondary).fullText()
            if let reason = unavailable {
                Label(reason, systemImage: "exclamationmark.triangle").foregroundStyle(.orange)
            }
            if vm.displayGpu3d {
                Label(
                    isRunning
                        ? "3D active pour cette séance (« glxinfo -B » dans la VM doit afficher « virgl »)."
                        : "3D prévue au prochain démarrage.",
                    systemImage: "cube")
                    .font(.callout).foregroundStyle(.secondary).fullText()
            }
        }
    }

    /// Section « Accélération 3D (expérimental) » : un seul interrupteur. Activer coupe Secure Boot
    /// (après confirmation), passe en 3D et arme l'installation du pilote, qui se fait toute seule au
    /// démarrage suivant (cœur Rust, bandeau de progression en haut de la fiche). Désactiver désinstalle
    /// le pilote, arrête Windows et repasse en 2D, puis propose de réactiver Secure Boot.
    private func gpu3d(idle: Bool) -> some View {
        let agent = model.agents[vm.name]
        let connected = isRunning && agent?.isConnected == true
        let unavailable = model.gpu3dUnavailableReason
        let driverLine = Gpu3dFlow.driverLine(
            gpu3d: vm.displayGpu3d, driverInstalled: vm.gpuDriverInstalled, phase: vm.gpu3dPhase)
        return Section("Accélération 3D (expérimental)") {
            Toggle(
                "Activer l'accélération 3D",
                isOn: Binding(
                    get: { vm.displayGpu3d || vm.gpu3dAfterInstall },
                    set: { on in
                        switch Gpu3dFlow.toggleAction(
                            turningOn: on, secureBoot: vm.secureBoot, driverInstalled: vm.gpuDriverInstalled,
                            driverSigned: vm.gpuDriverSigned)
                        {
                        case .confirmSecureBootCut: confirmingSecureBootCut = true
                        case .enable(let cut): Task { await model.enableGpu3d(vm.name, cutSecureBoot: cut) }
                        case .confirmUninstall: confirmingGpuDisable = true
                        case .disable: Task { await model.disableGpu3d(vm.name) }
                        }
                    })
            )
            .disabled(
                !vm.gpu3dAfterInstall && !Gpu3dFlow.toggleEnabled(
                    isOn: vm.displayGpu3d, state: vm.state, driverInstalled: vm.gpuDriverInstalled,
                    phase: vm.gpu3dPhase, idle: idle, hostAvailable: unavailable == nil))
            .help("VM arrêtée pour l'activer. Le pilote s'installe tout seul au démarrage suivant.")
            Text(
                vm.gpuDriverSigned
                    ? String(localized: "Direct3D 11 accéléré par le GPU du Mac. Le pilote 3D est signé par Microsoft : Secure Boot peut rester actif et Windows n'est pas mis en mode test. Il ajoute dans Windows un petit service qui a tous les droits sur la VM, pour régler la résolution. L'installation est automatique (Windows redémarre une fois). Fonctionnalité expérimentale.")
                    : String(localized: "Vulkan et Direct3D 11 accélérés par le GPU du Mac. Le pilote 3D n'est pas signé par Microsoft : Windows passe en mode test (filigrane « Mode test ») et Secure Boot est coupé. L'installation est automatique. Fonctionnalité expérimentale.")
            )
            .font(.callout).foregroundStyle(.secondary).fullText()
            if let reason = unavailable {
                Label(reason, systemImage: "exclamationmark.triangle").foregroundStyle(.orange)
            }
            if vm.gpu3dAfterInstall {
                Text("La 3D s'activera toute seule une fois Windows installé.")
                    .font(.callout).foregroundStyle(.secondary).fullText()
            }
            if vm.gpuDriverUpgrade {
                Label(
                    "Cette VM a l'ancien pilote 3D. Désactivez puis réactivez la 3D pour passer au pilote signé par Microsoft. Entre les deux, vous pourrez activer Secure Boot.",
                    systemImage: "arrow.triangle.2.circlepath"
                ).foregroundStyle(.secondary).fullText()
            }
            if vm.displayGpu3d, vm.gpu3dPhase == .pending {
                Text(
                    isRunning
                        ? "En attente de l'agent Ferrovisor dans Windows…"
                        : "Démarrez la VM : le pilote 3D s'installera tout seul dès que l'agent est connecté.")
                    .font(.callout).foregroundStyle(.secondary).fullText()
            }
            if let driverLine {
                Text(driverLine).foregroundStyle(.secondary)
            }
            if let err = vm.gpu3dError {
                Label(err, systemImage: "exclamationmark.triangle").foregroundStyle(.orange)
                    .textSelection(.enabled)
                Button {
                    Task { await model.retryGpu3d(vm.name) }
                } label: {
                    Label("Réessayer l'installation", systemImage: "arrow.clockwise")
                }
                .disabled(!idle)
            }
            if Gpu3dFlow.offersSecureBootRestore(
                restoreFlag: vm.restoreSecureBoot, secureBoot: vm.secureBoot, gpu3d: vm.displayGpu3d,
                state: vm.state)
            {
                HStack(spacing: 12) {
                    Label("Secure Boot avait été coupé pour la 3D.", systemImage: "lock.open")
                    Button("Réactiver Secure Boot") { Task { await model.restoreSecureBoot(vm.name) } }
                        .disabled(!idle)
                }
            }
            if vm.displayGpu3d {
                DisclosureGroup("Avancé") {
                    VStack(alignment: .leading, spacing: 6) {
                        HStack(spacing: 12) {
                            Button {
                                confirmingDriverInstall = true
                            } label: {
                                Label("Réinstaller le pilote 3D", systemImage: "square.and.arrow.down")
                            }
                            .disabled(!idle || !connected || Gpu3dFlow.isBusy(vm.gpu3dPhase))
                            .help("VM démarrée avec l'agent connecté ; Windows redémarre ensuite")
                        }
                        if let m = model.gpuDriverMessage[vm.name] {
                            Text(m).font(.callout).foregroundStyle(.secondary).fullText().textSelection(.enabled)
                        }
                    }
                    .padding(.top, 4)
                }
            }
        }
    }

    /// Section « Réseau » : une ligne par carte (menu du réseau, retrait) ; VM arrêtée pour modifier.
    private func networkSection(idle: Bool) -> some View {
        let nics = model.networkUI.nics[vm.name] ?? []
        let block = networkNicEditBlock(running: isRunning, stopped: isStopped)
        let editable = idle && block == nil
        return Section("Cartes réseau") {
            if let e = model.networkUI.nicsError[vm.name] {
                Text(e).font(.callout).foregroundStyle(.red).fullText().textSelection(.enabled)
            }
            if nics.isEmpty {
                Text(networkLegacyNotice()).font(.callout).foregroundStyle(.secondary).fullText()
                Button {
                    Task { await model.addNic(vm.name, network: networkDefaultName()) }
                } label: {
                    Label("Passer sur le réseau « \(networkDefaultName()) »", systemImage: "network")
                }
                .disabled(!editable)
            }
            ForEach(nics, id: \.index) { nic in
              VStack(alignment: .leading, spacing: 4) {
                HStack(spacing: 8) {
                    Text("Carte \(Int(nic.index) + 1)").frame(width: 60, alignment: .leading)
                    Picker(
                        "", selection: Binding(
                            get: { nic.network },
                            set: { net in Task { await model.setNicNetwork(vm.name, index: nic.index, network: net) } })
                    ) {
                        ForEach(networkMenuChoices(networks: model.networkUI.networks, current: nic.network), id: \.self) {
                            Text(networkLabel($0)).tag($0)
                        }
                    }
                    .labelsHidden()
                    .frame(width: 160)
                    .disabled(!editable)
                    Text(networkIpText(ip: nic.ip, vmActive: isRunning || vm.state == .starting))
                        .monospaced().foregroundStyle(.secondary)
                    Spacer()
                    Button {
                        Task { await model.removeNic(vm.name, index: nic.index) }
                    } label: {
                        Image(systemName: "minus.circle")
                    }
                    .buttonStyle(.borderless)
                    .help("Retirer cette carte")
                    .disabled(!editable || nics.count < 2)
                }
                NicLiveRow(vm: vm.name, nic: nic, running: isRunning, busy: !idle)
              }
            }
            HStack(spacing: 12) {
                if !nics.isEmpty {
                    Button {
                        Task { await model.addNic(vm.name, network: networkDefaultName()) }
                    } label: {
                        Label("Ajouter une carte", systemImage: "plus")
                    }
                    .disabled(!editable || !networkCanAddNic(count: UInt32(nics.count)))
                }
                Button {
                    openWindow(id: "networks")
                } label: {
                    Label("Réseaux…", systemImage: "point.3.connected.trianglepath.dotted")
                }
                if !nics.isEmpty {
                    Button {
                        openWindow(id: "capture", value: CaptureWindowTarget(vm: vm.name))
                    } label: {
                        Label("Capture…", systemImage: "waveform.path.ecg")
                    }
                    .help("Ouvre l'analyseur de trafic (type Wireshark) sur les cartes de cette VM")
                }
            }
            if let block, !nics.isEmpty { Text(block).font(.callout).foregroundStyle(.secondary).fullText() }
        }
    }

    /// Section « Partage » : dossier du Mac monté comme lecteur dans Windows (via l'agent).
    private func sharing(idle: Bool) -> some View {
        Section("Dossier partagé") {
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
            .help(vm.isLinux
                ? "Monte un dossier du Mac dans /media/ferrovisor-Mac (visible dans le gestionnaire de fichiers ; Samba, nécessite l'agent)"
                : "Monte un dossier du Mac comme lecteur \(vm.shareDriveLetter): dans Windows (Samba, nécessite l'agent)")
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
                Text(shareStatusText).foregroundStyle(.secondary).fullText()
            }
            if let hint = model.shareHint[vm.name] {
                Label(hint, systemImage: "exclamationmark.triangle").foregroundStyle(.orange)
            }
            if !model.sambaInstalled {
                Label("Serveur de dossiers partagés introuvable (fv-smbd ou Samba selon le réglage)", systemImage: "info.circle")
                    .foregroundStyle(.secondary).fullText()
            }
        }
    }

    /// Linux : récupérer des fichiers de la VM vers le Mac (la copie par glisser-déposer
    /// Linux → Mac n'existe pas : le chemin est saisi, le dossier d'arrivée choisi).
    @State private var fetchResults: [String: String] = [:]

    private var guestFiles: some View {
        Section("Fichiers de la VM") {
            Text("Glisser des fichiers du Mac sur l'écran de la VM les copie sur son bureau (sans bureau : dans ~/Ferrovisor).")
                .foregroundStyle(.secondary).fullText()
            Button {
                fetchFromGuest()
            } label: {
                Label("Récupérer un fichier de la VM…", systemImage: "arrow.down.doc")
            }
            .disabled(!isRunning || model.agents[vm.name]?.isConnected != true)
            .help("Copie un fichier ou dossier de la VM Linux (chemin absolu) dans un dossier du Mac")
            if let result = fetchResults[vm.name] { Text(result).foregroundStyle(.secondary).fullText() }
        }
    }

    private func fetchFromGuest() {
        let alert = NSAlert()
        alert.messageText = String(localized: "Chemin du fichier ou du dossier dans la VM")
        alert.informativeText = String(localized: "Chemin absolu, par exemple /home/utilisateur/Documents/rapport.pdf. Il est lu avec les droits de l'utilisateur de la VM.")
        let field = NSTextField(frame: NSRect(x: 0, y: 0, width: 360, height: 24))
        field.placeholderString = "/home/…"
        alert.accessoryView = field
        alert.addButton(withTitle: String(localized: "Choisir le dossier d'arrivée…"))
        alert.addButton(withTitle: String(localized: "Annuler"))
        guard alert.runModal() == .alertFirstButtonReturn else { return }
        let path = field.stringValue.trimmingCharacters(in: .whitespaces)
        guard path.hasPrefix("/") else {
            fetchResults[vm.name] = String(localized: "Le chemin doit être absolu (commencer par /).")
            return
        }
        let panel = NSOpenPanel()
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.canCreateDirectories = true
        panel.prompt = String(localized: "Copier ici")
        guard panel.runModal() == .OK, let folder = panel.url, let agent = model.agents[vm.name] else {
            return
        }
        let name = vm.name
        fetchResults[name] = String(localized: "Copie en cours…")
        Task { fetchResults[name] = await agent.fetchFromGuest(paths: [path], into: folder) }
    }

    /// « Monté sur Z: », échec signalé par l'agent, ou ce qui se passera au prochain démarrage.
    private var shareStatusText: String {
        let target = vm.isLinux ? "/media/ferrovisor-Mac" : "\(vm.shareDriveLetter):"
        guard isRunning else {
            return String(localized: "Sera monté sur \(target) au prochain démarrage de \(vm.isLinux ? String(localized: "la VM") : "Windows").")
        }
        guard let agent = model.agents[vm.name], agent.isConnected else {
            return String(localized: "Agent non connecté : montage en attente.")
        }
        guard let m = agent.mount else { return String(localized: "Montage en attente de l'agent…") }
        if vm.isLinux { return m.ok ? String(localized: "Monté sur \(m.message)") : String(localized: "Échec du montage : \(m.message)") }
        return m.ok ? String(localized: "Monté sur \(m.letter): (\(m.message))") : String(localized: "Échec du montage : \(m.message)")
    }

    private func row(
        _ title: String, _ value: String, tone: LinuxDesktopLogic.Tone? = nil
    ) -> some View {
        LabeledContent(title) {
            Text(value)
                .foregroundStyle(tone == .warning ? Color.orange : Color.secondary)
                .textSelection(.enabled)
                .fullText()
                .multilineTextAlignment(.trailing)
        }
    }
}

/// Suppression et arrêt forcé.
private struct MachineDialogs: ViewModifier {
    @Environment(AppModel.self) private var model
    let vm: VmInfo
    @Binding var confirmingForceStop: Bool

    func body(content: Content) -> some View {
        @Bindable var model = model
        return content
        .confirmationDialog(
            "Supprimer « \(vm.name) » ?", isPresented: $model.confirmingDelete, titleVisibility: .visible
        ) {
            Button("Supprimer définitivement", role: .destructive) {
                Task { await model.delete(vm.name) }
            }
        } message: {
            Text("La VM et son disque seront supprimés. Cette action est irréversible.")
        }
        .confirmationDialog(
            "Forcer l'arrêt de « \(vm.name) » ?", isPresented: $confirmingForceStop, titleVisibility: .visible
        ) {
            Button("Forcer l'arrêt", role: .destructive) {
                Task { await model.stop(vm.name, force: true) }
            }
        } message: {
            Text("La VM est coupée comme si on débranchait l'ordinateur : le travail non enregistré est perdu.")
        }
    }
}

/// Confirmations de l'accélération 3D de Windows. Portées par la fiche entière : la proposition de
/// réactiver Secure Boot peut arriver pendant qu'un autre onglet est affiché.
private struct Gpu3dDialogs: ViewModifier {
    @Environment(AppModel.self) private var model
    let vm: VmInfo
    @Binding var confirmingSecureBootCut: Bool
    @Binding var confirmingDriverInstall: Bool
    @Binding var confirmingGpuDisable: Bool

    func body(content: Content) -> some View {
        content
        .confirmationDialog(
            Gpu3dFlow.secureBootDialogTitle, isPresented: $confirmingSecureBootCut, titleVisibility: .visible
        ) {
            Button(Gpu3dFlow.secureBootDialogConfirm) {
                Task { await model.enableGpu3d(vm.name, cutSecureBoot: true) }
            }
        } message: {
            Text(Gpu3dFlow.secureBootDialogMessage)
        }
        .confirmationDialog(
            "Réinstaller le pilote 3D dans « \(vm.name) » ?", isPresented: $confirmingDriverInstall,
            titleVisibility: .visible
        ) {
            Button(vm.gpuDriverSigned ? String(localized: "Réinstaller le pilote") : String(localized: "Activer le mode test et réinstaller")) {
                Task { await model.installGpuDriver(vm.name, testsigning: true) }
            }
        } message: {
            Text(
                vm.gpuDriverSigned
                    ? String(localized: "Windows redémarrera.")
                    : String(localized: "Windows redémarrera. Le certificat de test est ajouté aux autorités de confiance de Windows et le mode test (filigrane « Mode test ») reste actif."))
        }
        .confirmationDialog(
            Gpu3dFlow.uninstallDialogTitle, isPresented: $confirmingGpuDisable, titleVisibility: .visible
        ) {
            Button(Gpu3dFlow.uninstallDialogConfirm) {
                Task { await model.disableGpu3d(vm.name) }
            }
        } message: {
            Text(Gpu3dFlow.uninstallDialogMessage(running: vm.state == .running))
        }
        .confirmationDialog(
            Gpu3dFlow.restoreSecureBootTitle,
            isPresented: Binding(
                get: { model.secureBootOffer == vm.name },
                set: { if !$0 { model.secureBootOffer = nil } }),
            titleVisibility: .visible
        ) {
            Button(Gpu3dFlow.restoreSecureBootConfirm) {
                Task { await model.restoreSecureBoot(vm.name) }
            }
            Button("Laisser coupé", role: .cancel) { model.secureBootOffer = nil }
        } message: {
            Text(Gpu3dFlow.restoreSecureBootMessage)
        }
    }
}

/// Relevés et feuilles de l'onglet Réseau.
private struct NetworkTasks: ViewModifier {
    @Environment(AppModel.self) private var model
    @State private var visibility = VisibilityGate()
    let vm: VmInfo
    private var isRunning: Bool { vm.state == .running }

    func body(content: Content) -> some View {
        content
        .windowVisibility(visibility)
        // Statistiques en direct : une fois par seconde tant que la VM tourne et que la fiche est affichée.
        .task(id: "stats-\(vm.name)-\(vm.state)") {
            guard isRunning || vm.state == .starting else {
                model.networkUI.stats[vm.name] = nil
                return
            }
            var tick = 0
            while !Task.isCancelled {
                await visibility.waitUntilVisible()
                if Task.isCancelled { return }
                await model.refreshStats(vm.name)
                // L'adresse arrive quelques secondes après le démarrage : relecture chaque seconde
                // tant qu'une carte n'en a pas, toutes les 5 s ensuite (bail renouvelé, changé).
                if networkShouldReloadNics(tick: Int64(tick), nics: model.networkUI.nics[vm.name] ?? [], vmActive: true) {
                    await model.loadNics(vm.name)
                }
                tick += 1
                try? await Task.sleep(for: .seconds(1))
            }
        }
        .sheet(item: Binding(
            get: { model.networkUI.firewallTarget?.vm == vm.name && model.networkUI.sheetOrigin == .standard ? model.networkUI.firewallTarget : nil },
            set: { model.networkUI.firewallTarget = $0 }
        )) { _ in
            FirewallSheet().environment(model)
        }
        .sheet(item: Binding(
            get: { model.networkUI.shapeTarget?.vm == vm.name && model.networkUI.sheetOrigin == .standard ? model.networkUI.shapeTarget : nil },
            set: { model.networkUI.shapeTarget = $0 }
        )) { _ in
            ShapeSheet().environment(model)
        }
        .sheet(item: Binding(
            get: { model.networkUI.egressTarget?.vm == vm.name && model.networkUI.sheetOrigin == .standard ? model.networkUI.egressTarget : nil },
            set: { model.networkUI.egressTarget = $0 }
        )) { _ in
            ProxySheet().environment(model)
        }
    }
}

/// Icône d'une VM selon son système.
struct VmIcon: View {
    let vm: VmInfo
    let size: CGFloat

    var body: some View {
        Image(systemName: vm.isLinux ? "terminal.fill" : "macwindow")
            .font(.system(size: size * 0.48, weight: .medium))
            .foregroundStyle(.white)
            .frame(width: size, height: size)
            .background(
                (vm.isLinux ? Color.rust : Color.blue).gradient,
                in: RoundedRectangle(cornerRadius: size * 0.24))
            .accessibilityHidden(true)
    }
}

extension View {
    /// Texte explicatif affiché en entier : la fiche impose une seule ligne (`lineLimit(1)`) à ses libellés.
    func fullText() -> some View {
        lineLimit(nil).fixedSize(horizontal: false, vertical: true)
    }
}
