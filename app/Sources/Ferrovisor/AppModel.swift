import AVFoundation
import AppKit
import FerrovisorKit
import Observation

/// État de l'interface (thread principal).
@MainActor @Observable
final class AppModel {
    var vms: [VmInfo] = []
    var selection: String?
    /// Opérations en cours, par nom de VM (texte affiché avec l'indicateur de progression).
    var pending: [String: String] = [:]
    /// Première lecture de la liste faite (avant : ni « Aucune VM », ni fiche vide).
    private(set) var loaded = false
    /// Onglet affiché de la fiche, gardé en passant d'une VM à l'autre.
    var detailTab = DetailTab.summary
    /// Ce que cette installation sait faire : relevé hors du fil de l'interface.
    private(set) var support = HostSupport()
    var sambaInstalled: Bool { support.sharing }
    /// Avertissement sur le dossier partagé (Samba absent, redémarrage nécessaire), par VM.
    var shareHint: [String: String] = [:]
    /// Message d'aide affiché après l'attache du média des outils, par nom de VM.
    var toolsHint: [String: String] = [:]
    let updates = UpdateCheck()
    let menuBar = MenuBarSettings()
    /// Toute erreur posée ici s'affiche aussitôt, sur la fenêtre regardée (voir `ErrorAlert`).
    var errorMessage: String? {
        didSet { if let errorMessage { errorAlert.show(errorMessage) } }
    }
    @ObservationIgnored private let errorAlert = ErrorAlert()
    /// Opérations qu'un arrêt de l'app interromprait (voir `hasCriticalOperation`).
    @ObservationIgnored var criticalOperations = 0
    @ObservationIgnored private var diskFullShown: Set<String> = []
    var toolChecks: [ToolCheck] = []
    var showNewVM = false
    /// VM dont on demande la confirmation, par son nom : la fiche affichée peut changer entre-temps.
    var deleting: String?
    var forcingStop: String?
    /// VM dont la feuille « Matériel » est ouverte.
    var editingHardware: String?
    let draft = NewVMDraft()
    /// État de la fenêtre « Instantanés » et de la feuille « Cloner… ».
    let snapshotUI = SnapshotUI()
    let cloneUI = CloneUI()
    let importUI = ImportUI()
    /// Fenêtre « Réseaux » et cartes réseau des VM (étape 15a).
    let networkUI = NetworkUI()
    /// Section « Tunnels » de la fiche d'une VM (étape 15f).
    let tunnelUI = TunnelUI()
    /// Fenêtre « Topologie du réseau » (étape 15g).
    let topology = TopologyUI()
    /// VM de la fenêtre Écran clé (observable : les menus se mettent à jour) ; voir `MenuTarget`.
    private(set) var keyDisplayVM: String?
    @ObservationIgnored private var displayTracker = DisplayKeyTracker()
    /// Avancement (0 à 1) de l'opération en cours, par VM ; absent = indéterminé.
    var progress: [String: Double] = [:]

    /// Liens avec l'agent invité, par nom de VM en marche.
    var agents: [String: AgentModel] = [:]

    /// Taille courante de l'écran invité (pixels), par VM dont la fenêtre Écran est ouverte.
    var displaySizes: [String: PixelSize] = [:]

    /// Chemin de redimensionnement qui a fonctionné, par VM (en mémoire seulement).
    @ObservationIgnored var resizePaths: [String: ResizePathKind] = [:]
    /// Surface maximale (pixels) apprise par VM après le refus d'une taille trop grande (pilote 2D).
    @ObservationIgnored var resizeLimits: [String: Int] = [:]

    /// Sessions d'affichage ouvertes, par nom de VM (une fenêtre « Écran » chacune).
    @ObservationIgnored private var displayModels: [String: DisplayModel] = [:]
    @ObservationIgnored private var extraDisplayModels: [ExtraScreen: DisplayModel] = [:]

    /// VM dont la finalisation d'installation a déjà été tentée (une seule fois par passage en
    /// `finalizing`, jamais de boucle si elle échoue).
    @ObservationIgnored private var finishTried: Set<String> = []

    let service = VmService()
    let limits: HostLimits
    /// Mode Cohérence (fenêtres de Windows sur le bureau du Mac).
    let coherence = CoherenceController()

    init() {
        limits = service.hostLimits()
        coherence.model = self
    }

    // MARK: Fenêtre Écran clé (cible des menus)

    func displayWindowAppeared(_ window: Int, vm: String, isKey: Bool) {
        displayTracker.register(window: window, vm: vm, isKey: isKey)
        keyDisplayVM = displayTracker.keyVM
    }

    func displayWindowBecameKey(_ window: Int) {
        displayTracker.becameKey(window: window)
        keyDisplayVM = displayTracker.keyVM
    }

    func displayWindowResignedKey(_ window: Int) {
        displayTracker.resignedKey(window: window)
        keyDisplayVM = displayTracker.keyVM
    }

    func displayWindowClosed(_ window: Int) {
        displayTracker.unregister(window: window)
        keyDisplayVM = displayTracker.keyVM
    }

    /// VM visée par un menu, calculée au moment du clic : valeur focalisée de SwiftUI si elle est
    /// là, sinon la fenêtre clé du moment (lue directement dans AppKit, jamais périmée), sinon la
    /// VM suivie, la Cohérence en cours, la sélection.
    func menuTarget(focused: String?) -> String? {
        let live = displayTracker.vm(forWindow: NSApp.keyWindow.map { ObjectIdentifier($0).hashValue })
        return MenuTarget.resolve(
            focused: focused, keyDisplay: live ?? keyDisplayVM, coherenceActive: coherence.activeVM,
            selection: selection)
    }

    /// Une opération en cours s'arrêterait avec l'app (les VM, elles, continuent sans elle).
    var hasCriticalOperation: Bool { criticalOperations > 0 || draft.creating || cloneUI.working }

    func openNewVM() {
        draft.reset(limits: limits)
        showNewVM = true
    }

    var missingTools: [ToolCheck] { toolChecks.filter { !$0.ok } }

    var selectedVM: VmInfo? { vms.first { $0.name == selection } }

    func loadDoctor() async {
        async let support = service.hostSupport()
        toolChecks = await service.doctor()
        self.support = await support
    }

    /// Suit les VM tant que l'app tourne : la barre des menus vit sans fenêtre.
    func run(atLogin: Bool) async {
        await refresh()
        if atLogin {
            // Une par une : leurs démarrages simultanés se disputeraient le disque.
            for name in LoginStart.targets(vms) { await start(name) }
        }
        var last = Date()
        var lastAuto = Date()
        while !Task.isCancelled {
            try? await Task.sleep(for: .seconds(2))
            let interval = PollPolicy.listInterval(
                idle: pending.isEmpty && vms.allSatisfy { $0.state == .stopped },
                hidden: Self.nothingOnScreen)
            // Marge d'une demi-seconde : le sommeil n'est pas exact.
            guard Date().timeIntervalSince(last) > interval - 0.5 else { continue }
            await refresh()
            last = Date()
            if last.timeIntervalSince(lastAuto) > 300 {
                lastAuto = last
                await takeAutoSnapshots()
            }
        }
    }

    /// App cachée, ou plus aucune fenêtre visible.
    private static var nothingOnScreen: Bool {
        NSApp.isHidden
            || !NSApp.windows.contains {
                $0.styleMask.contains(.titled) && $0.occlusionState.contains(.visible)
            }
    }

    /// Rapport à joindre à un signalement : choix du fichier, écriture, puis Finder.
    func exportDiagnostic() async {
        let panel = NSSavePanel()
        panel.nameFieldStringValue = "ferrovisor-diagnostic.txt"
        panel.message = String(
            localized: "Le rapport contient les versions, les réglages techniques et la fin des journaux. Les noms, adresses et chemins personnels en sont retirés ; relisez-le avant de le publier.")
        guard panel.runModal() == .OK, let url = panel.url else { return }
        do {
            try await service.exportDiagnostic(to: url)
            NSWorkspace.shared.activateFileViewerSelecting([url])
        } catch {
            errorMessage = message(for: error)
        }
    }

    func setStartAtLogin(_ name: String, _ on: Bool) async {
        do {
            try await service.setStartAtLogin(name, on)
            await refresh()
            if try !menuBar.syncLoginItem(wanted: vms.contains { $0.startAtLogin }) {
                errorMessage = String(
                    localized: "macOS n'autorise pas Ferrovisor à s'ouvrir avec la session. Activez-le dans Réglages Système › Général › Ouverture.")
            }
        } catch {
            errorMessage = message(for: error)
            await refresh()
        }
    }

    /// Appareils du Mac proposés à chaque VM (voir `UsbViews.swift`).
    var usbDevices: [String: [UsbDeviceInfo]] = [:]
    var usbBusy: String?

    /// Les lectures tournent en parallèle et peuvent finir dans le désordre.
    @ObservationIgnored private var listRequested = 0
    @ObservationIgnored private var listApplied = 0

    func refresh() async {
        listRequested += 1
        let request = listRequested
        do {
            let list = try await service.list()
            guard request > listApplied else { return }
            listApplied = request
            // Une affectation redessine tout ce qui lit la liste, même identique.
            let changed = vms != list
            if changed { vms = list }
            if !loaded { loaded = true }
            syncAgents()
            finishInstallations(list)
            driveGpu3d(list)
            warnDiskFull(list)
            if changed {
                // Au tour suivant : changer la sélection pendant que la liste applique ses nouvelles
                // lignes la rappelle au milieu de son travail (avertissement d'AppKit).
                DispatchQueue.main.async { self.repairSelection() }
            } else {
                repairSelection()
            }
        } catch {
            errorMessage = message(for: error)
        }
    }

    /// Une VM existante reste toujours sélectionnée.
    private func repairSelection() {
        if let sel = selection, vms.contains(where: { $0.name == sel }) { return }
        selection = (vms.first { $0.state == .running } ?? vms.first)?.name
    }

    /// Le disque du Mac s'est rempli : le moteur a figé la VM avant que son système n'en souffre.
    private func warnDiskFull(_ list: [VmInfo]) {
        let full = Set(list.filter(\.diskFull).map(\.name))
        for name in full.subtracting(diskFullShown).sorted() {
            errorMessage = String(
                localized: "Le disque du Mac est plein : « \(name) » est en pause, rien n'est perdu. Libérez de la place, puis reprenez-la.")
        }
        diskFullShown = full
    }

    /// Installation automatique terminée (Windows s'est éteint seul, agent vu, aucun arrêt demandé) :
    /// éjecte l'ISO et redémarre la VM, sans geste. Marche aussi pour une installation lancée par
    /// `fvctl` (l'état est dans le bundle) ; si l'app était fermée, `start` rattrape de lui-même.
    private func finishInstallations(_ list: [VmInfo]) {
        for vm in list {
            if vm.installPhase != .finalizing {
                finishTried.remove(vm.name)
                continue
            }
            let go = InstallProgress.shouldFinish(
                phase: vm.installPhase, state: vm.state,
                alreadyTried: finishTried.contains(vm.name), busy: pending[vm.name] != nil)
            guard go else { continue }
            finishTried.insert(vm.name)
            let name = vm.name
            // `pending` est posé tout de suite : le prochain rafraîchissement ne relance rien.
            pending[name] = InstallProgress.finalizingLabel
            Task { await finishInstall(name) }
        }
    }

    /// Reprend une installation automatique Linux en échec (disque vierge, redémarrage).
    func retryInstall(_ name: String) async {
        await run(name, String(localized: "Reprise de l'installation…")) { try await service.retryInstall(name) }
    }

    /// Abandonne l'installation automatique Linux : installation assistée, média de réponses effacé.
    func revertInstallToManual(_ name: String) async {
        await run(name, String(localized: "Retour à l'installation manuelle…")) {
            try await service.revertInstallToManual(name)
        }
    }

    func finishInstall(_ name: String) async {
        await run(name, InstallProgress.finalizingLabel) { try await service.finishInstall(name) }
    }

    /// Un lien d'agent par VM en marche ; fermé quand la VM s'arrête ou disparaît.
    private func syncAgents() {
        for vm in vms where vm.state == .running {
            // `agents` n'est affecté que pour une entrée manquante : toute affectation redessine.
            if let agent = agents[vm.name] {
                agent.setClipboardEnabled(vm.clipboardSharing)
                continue
            }
            let agent = AgentModel(name: vm.name, clipboardEnabled: vm.clipboardSharing) {
                [weak self] in self?.errorMessage = $0
            }
            agent.setClipboardEnabled(vm.clipboardSharing)
            agents[vm.name] = agent
        }
        let running = Set(vms.filter { $0.state == .running }.map(\.name))
        for name in agents.keys where !running.contains(name) {
            agents.removeValue(forKey: name)?.close()
        }
    }

    /// Active ou coupe le partage du presse-papiers (persisté, effet immédiat).
    func setClipboardSharing(_ name: String, _ enabled: Bool) async {
        agents[name]?.setClipboardEnabled(enabled)
        do {
            try await service.setClipboardSharing(name, enabled)
        } catch {
            errorMessage = message(for: error)
        }
        await refresh()
    }

    /// Applique un changement de dossier partagé ; si la VM tourne avec l'agent, il est pris en
    /// compte tout de suite quand c'est possible.
    private func changeShare(
        _ name: String, changed: SharedFolderInfo? = nil, _ change: () async throws -> ShareChange
    ) async {
        do {
            let ch = try await change()
            shareHint[name] = Self.shareHintText(ch)
            if !ch.restartNeeded { agents[name]?.remountShare(changed) }
        } catch {
            errorMessage = message(for: error)
        }
        await refresh()
    }

    /// Retire un dossier partagé et le démonte dans la VM.
    func removeShare(_ name: String, _ share: SharedFolderInfo) async {
        do {
            let ch = try await service.removeShare(name, share: share.name)
            shareHint[name] = Self.shareHintText(ch)
            agents[name]?.unmountShare(share)
        } catch {
            errorMessage = message(for: error)
        }
        await refresh()
    }

    /// Choix d'un ou plusieurs dossiers à partager.
    func addShareFolders(_ name: String) async {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = true
        panel.canCreateDirectories = true
        panel.prompt = String(localized: "Partager")
        panel.message = String(localized: "Dossiers du Mac à partager avec la VM")
        panel.directoryURL = FileManager.default.homeDirectoryForCurrentUser
        guard panel.runModal() == .OK else { return }
        for url in panel.urls {
            await changeShare(name) {
                try await service.addShare(name, path: url.path, readOnly: false)
            }
        }
    }

    func setShareReadOnly(_ name: String, _ share: SharedFolderInfo, _ readOnly: Bool) async {
        await changeShare(name, changed: share) {
            try await service.setShareReadOnly(name, share: share.name, readOnly)
        }
    }

    static func shareHintText(_ ch: ShareChange) -> String? {
        if ch.sambaMissing {
            return String(localized: "Installez Samba : brew install samba (le dossier ne sera pas partagé sans lui).")
        }
        if ch.restartNeeded {
            return String(localized: "Redémarrez la VM pour appliquer le changement de dossiers partagés.")
        }
        return nil
    }

    /// Redémarre Windows (nécessite l'agent).
    func rebootWindows(_ name: String) {
        agents[name]?.shutdown(reboot: true)
    }

    // MARK: Accélération 3D (expérimental)

    /// Pourquoi la 3D est indisponible (pile 3D absente), `nil` si possible.
    var gpu3dUnavailableReason: String? { support.gpu3dUnavailable }
    /// Les nouvelles VM Windows ont la 3D par défaut (avec Secure Boot) sur ce Mac.
    var gpu3dDefault: Bool { support.gpu3dDefault }
    var gpu3dLinuxUnavailableReason: String? { support.gpu3dLinuxUnavailable }

    /// Active ou coupe la 3D expérimentale d'une VM Linux (étape 20c : OpenGL par virgl, Vulkan par
    /// Venus ; VM arrêtée, effet au prochain démarrage ; aucun pilote à installer).
    func setLinuxGpu3d(_ name: String, _ on: Bool) async {
        await run(name, on ? String(localized: "Activation de la 3D…") : String(localized: "Désactivation de la 3D…")) {
            try await service.setDisplayGpu3d(name, on)
        }
    }

    /// État Secure Boot par VM (rafraîchi à l'affichage de la fiche et après un changement).
    var secureBoot: [String: SecureBootInfo] = [:]

    func refreshSecureBoot(_ name: String) async {
        if let info = try? await service.secureBootInfo(name), secureBoot[name] != info { secureBoot[name] = info }
    }

    /// Active ou coupe Secure Boot (VM arrêtée) ; refusé par le cœur si la 3D est utilisée.
    func setSecureBoot(_ name: String, _ enabled: Bool) async {
        await run(name, enabled ? String(localized: "Activation de Secure Boot…") : String(localized: "Désactivation de Secure Boot…")) {
            try await service.setSecureBoot(name, enabled)
        }
        await refreshSecureBoot(name)
    }

    /// Message de la dernière opération sur le pilote 3D, par VM.
    var gpuDriverMessage: [String: String] = [:]

    @ObservationIgnored private var gpu3dTried: Set<String> = []
    /// VM dont la 3D vient d'être coupée : la fiche propose de réactiver Secure Boot.
    var secureBootOffer: String?

    /// Active la 3D (VM arrêtée) : coupe Secure Boot si `cutSecureBoot` (déjà confirmé), passe en
    /// 3D et arme l'installation automatique du pilote (cœur Rust). Au prochain démarrage, dès que
    /// l'agent est connecté, `driveGpu3d` la mène sans autre clic. Démarre la VM si `thenStart`.
    func enableGpu3d(_ name: String, cutSecureBoot: Bool, thenStart: Bool = false) async {
        gpu3dTried.remove(name)
        gpuDriverMessage[name] = nil
        let ok = await run(name, String(localized: "Activation de la 3D…")) {
            try await service.enableGpu3d(name, cutSecureBoot: cutSecureBoot)
        }
        await refreshSecureBoot(name)
        if thenStart, ok { await start(name) }
    }

    /// Coupe la 3D. Pilote installé : la désinstallation est armée (la VM est démarrée au besoin,
    /// `driveGpu3d` la mène, puis Windows s'arrête et la VM repasse en 2D). Sinon : retour au 2D
    /// immédiat (VM arrêtée).
    func disableGpu3d(_ name: String) async {
        gpu3dTried.remove(name)
        gpuDriverMessage[name] = nil
        var needsStart = false
        let ok = await run(name, String(localized: "Désactivation de la 3D…")) {
            let uninstall = try await service.disableGpu3d(name)
            needsStart = uninstall && vms.first(where: { $0.name == name })?.state == .stopped
        }
        if needsStart, ok { await start(name) }
    }

    /// Relance l'installation automatique après un échec.
    func retryGpu3d(_ name: String) async {
        gpu3dTried.remove(name)
        await run(name, String(localized: "Nouvel essai…")) { try await service.retryGpu3d(name) }
    }

    /// Réactive Secure Boot (VM arrêtée, 3D coupée) et ferme la proposition.
    func restoreSecureBoot(_ name: String) async {
        secureBootOffer = nil
        await run(name, String(localized: "Réactivation de Secure Boot…")) { try await service.restoreSecureBoot(name) }
        await refreshSecureBoot(name)
    }

    /// Mène l'opération 3D armée (installation du pilote, redémarrage de Windows, vérification, ou
    /// désinstallation) dès que la VM tourne avec l'agent connecté : une tentative par armement.
    /// Toute la logique est dans le cœur Rust ; l'état s'affiche via `VmInfo.gpu3dPhase`.
    private func driveGpu3d(_ list: [VmInfo]) {
        for vm in list {
            if Gpu3dFlow.forgetsAttempt(phase: vm.gpu3dPhase, state: vm.state) {
                gpu3dTried.remove(vm.name)
                continue
            }
            let client = agents[vm.name]?.gpuClient
            guard
                Gpu3dFlow.shouldRun(
                    phase: vm.gpu3dPhase, state: vm.state, agentConnected: client != nil,
                    alreadyTried: gpu3dTried.contains(vm.name), busy: pending[vm.name] != nil),
                let client
            else { continue }
            let name = vm.name
            gpu3dTried.insert(name)
            pending[name] = vm.gpu3dLabel ?? String(localized: "Pilote 3D…")
            Task { await runGpu3dTask(name, client) }
        }
    }

    private func runGpu3dTask(_ name: String, _ client: AgentClient) async {
        criticalOperations += 1
        defer {
            pending[name] = nil
            criticalOperations -= 1
        }
        do {
            let r = try await Task.detached { try client.runGpu3dTask() }.value
            if r.finished {
                gpuDriverMessage[name] = r.message
                if r.error == nil, vms.first(where: { $0.name == name })?.restoreSecureBoot == true {
                    secureBootOffer = name
                }
            }
        } catch {
            errorMessage = message(for: error)
        }
        await refresh()
        if let vm = vms.first(where: { $0.name == name }),
            Gpu3dFlow.offersSecureBootRestore(
                restoreFlag: vm.restoreSecureBoot, secureBoot: vm.secureBoot,
                gpu3d: vm.displayGpu3d, state: vm.state)
        {
            secureBootOffer = name
        } else if secureBootOffer == name {
            secureBootOffer = nil
        }
    }

    /// Installe le pilote 3D dans Windows (agent connecté) : certificat, mode test, pilote, puis
    /// redémarrage de Windows. `testsigning` : l'utilisateur a confirmé l'activation du mode test.
    func installGpuDriver(_ name: String, testsigning: Bool) async {
        guard let client = agents[name]?.gpuClient else {
            errorMessage = String(localized: "L'agent Ferrovisor n'est pas connecté : démarrez Windows et attendez l'agent.")
            return
        }
        gpuDriverMessage[name] = nil
        criticalOperations += 1
        defer { criticalOperations -= 1 }
        await run(name, String(localized: "Installation du pilote 3D dans Windows… (quelques minutes)")) {
            let r = try await Task.detached { try client.installGpuDriver(testsigning: testsigning) }.value
            gpuDriverMessage[name] = r.message
            if !r.ok { errorMessage = String(localized: "Pilote 3D : \(r.message)") }
            else if r.rebootRequired { rebootWindows(name) }
        }
    }

    /// VM dont l'abandon de l'état suspendu attend une confirmation.
    var discarding: String?

    /// Renvoie `true` si `work` a réussi (l'échec est affiché).
    @discardableResult
    func run(_ name: String, _ label: String, _ work: () async throws -> Void) async -> Bool {
        pending[name] = label
        defer { pending[name] = nil }
        var ok = true
        do {
            try await work()
        } catch {
            ok = false
            errorMessage = message(for: error)
        }
        await refresh()
        return ok
    }

    /// Refus du micro déjà signalé depuis l'ouverture de l'app.
    @ObservationIgnored private var micRefusalShown = false

    /// Démarre la VM ; renvoie `true` si le démarrage a réussi.
    @discardableResult
    func start(_ name: String) async -> Bool {
        var ok = false
        if (try? await service.startErasesDisk(name)) == true, !confirmEraseOnStart(name) { return false }
        finishTried.remove(name)
        let resuming = vms.first { $0.name == name }?.suspended == true
        let label =
            resuming
            ? String(localized: "Reprise de la mémoire…")
            : String(localized: "Démarrage… appui automatique sur la touche de boot")
        await run(name, label) {
            try await service.start(name)
            ok = true
        }
        if ok, let vm = vms.first(where: { $0.name == name }), vm.audio, vm.mic {
            Task { await checkMicAccess(name) }
        }
        return ok
    }

    /// macOS peut oublier l'accord du micro (app mise à jour) ou ne l'avoir jamais demandé (micro
    /// activé par `fvctl`) : la VM n'enregistrerait que du silence, sans explication. Appelé après
    /// le démarrage, que la question de macOS ne doit pas retenir.
    private func checkMicAccess(_ name: String) async {
        if await AVCaptureDevice.requestAccess(for: .audio) { return }
        guard !micRefusalShown else { return }
        micRefusalShown = true
        errorMessage = String(
            localized: "« \(name) » n'entendra pas le micro : macOS le refuse à Ferrovisor. Autorisez-le dans Réglages Système › Confidentialité et sécurité › Microphone, ou désactivez le micro de cette machine.")
    }

    private func confirmEraseOnStart(_ name: String) -> Bool {
        let alert = NSAlert()
        alert.alertStyle = .critical
        alert.messageText = String(localized: "Réinstaller « \(name) » depuis le début ?")
        alert.informativeText = InstallProgress.eraseWarning
        alert.addButton(withTitle: String(localized: "Annuler"))
        alert.addButton(withTitle: String(localized: "Réinstaller depuis le début")).hasDestructiveAction = true
        NSApp.activate()
        return alert.runModal() == .alertSecondButtonReturn
    }

    func pause(_ name: String) async {
        await run(name, String(localized: "Mise en pause…")) { try await service.pause(name) }
    }

    func unpause(_ name: String) async {
        await run(name, String(localized: "Reprise…")) { try await service.unpause(name) }
    }

    func suspend(_ name: String) async {
        criticalOperations += 1
        defer { criticalOperations -= 1 }
        await run(name, String(localized: "Enregistrement de la mémoire…")) {
            try await service.suspend(name)
        }
    }

    func discardSuspended(_ name: String) async {
        await run(name, String(localized: "Abandon de l'état suspendu…")) {
            try await service.discardSuspended(name)
        }
    }

    func displayModel(for name: String) -> DisplayModel {
        if let m = displayModels[name] { return m }
        let resizer = DisplayResizeController(
            name: name,
            remembered: resizePaths[name],
            agent: { [weak self] in self?.agents[name] },
            remember: { [weak self] in self?.resizePaths[name] = $0 },
            onSize: { [weak self] in self?.displaySizes[name] = $0 },
            virtioOnly: { [weak self] in
                self?.vms.first { $0.name == name }?.displayGpu3d ?? false
            },
            pixelLimit: resizeLimits[name],
            rememberLimit: { [weak self] in self?.resizeLimits[name] = $0 })
        let m = DisplayModel(name: name, resizer: resizer)
        displayModels[name] = m
        return m
    }

    /// Un écran supplémentaire : sa taille passe toujours par la carte graphique, jamais par l'agent.
    func extraDisplayModel(for target: ExtraScreen) -> DisplayModel {
        if let m = extraDisplayModels[target] { return m }
        let resizer = DisplayResizeController(
            name: "\(target.vm) (\(target.screen + 1))", remembered: nil, agent: { nil },
            remember: { _ in }, onSize: { _ in }, virtioOnly: { true })
        let m = DisplayModel(name: target.vm, screen: target.screen, resizer: resizer)
        extraDisplayModels[target] = m
        return m
    }

    func closeExtraDisplay(_ target: ExtraScreen) {
        extraDisplayModels.removeValue(forKey: target)?.close()
    }

    func setExtraScreens(_ name: String, _ extra: Int) async {
        do {
            try await service.setExtraScreens(name, extra)
        } catch {
            errorMessage = message(for: error)
        }
        await refresh()
    }

    func closeDisplay(_ name: String) {
        displayModels.removeValue(forKey: name)?.close()
    }

    func stop(_ name: String, force: Bool) async {
        await run(name, force ? String(localized: "Arrêt forcé…") : String(localized: "Arrêt en cours…")) {
            try await service.stop(name, force: force)
        }
    }

    /// Éteint `machines` avant le Mac ; renvoie un message par machine qui n'a pas pu l'être.
    func stopForMacShutdown(_ machines: [MacShutdown.Machine]) async -> [String] {
        for m in machines { pending[m.name] = String(localized: "Arrêt en cours…") }
        let service = service
        let failed = await MacShutdown.stopAll(
            machines, resume: { try await service.unpause($0) },
            stop: { try await service.stop($0, force: false) })
        for m in machines { pending[m.name] = nil }
        await refresh()
        return failed.map { String(localized: "« \($0.name) » : \(message(for: $0.error))") }
    }

    func eject(_ name: String) async {
        await run(name, String(localized: "Éjection de l'ISO…")) { try await service.eject(name) }
    }

    /// Attache le média des outils ; renvoie `true` si réussi. Le premier appel télécharge
    /// ~880 Mo (virtio-win), d'où le libellé détaillé.
    @discardableResult
    func attachTools(_ name: String) async -> Bool {
        var ok = false
        await run(
            name,
            String(localized: "Préparation du média des outils… (le premier téléchargement pèse ~880 Mo)")
        ) {
            try await service.attachTools(name)
            ok = true
        }
        if ok { toolsHint[name] = Self.toolsHintText }
        return ok
    }

    func detachTools(_ name: String) async {
        toolsHint[name] = nil
        await run(name, String(localized: "Retrait du média des outils…")) { try await service.detachTools(name) }
    }

    static let toolsHintText = String(localized: "Dans Windows, ouvrez le lecteur FV_TOOLS et lancez Installer.cmd.")

    /// Change le mode clavier : appliqué tout de suite à l'écran ouvert, puis persisté.
    func setKeyboardMode(_ name: String, _ mode: KeyboardMode) async {
        displayModel(for: name).applyKeyboardMode(mode)
        do {
            try await service.setKeyboardMode(name, mode)
        } catch {
            errorMessage = message(for: error)
        }
        await refresh()
    }

    /// Résolution qui suit la fenêtre ou fixe : appliqué tout de suite, puis persisté.
    func setDisplayResize(_ name: String, _ mode: DisplayResize) async {
        displayModel(for: name).applySettings(resize: mode, retina: nil)
        do {
            try await service.setDisplayResize(name, mode)
        } catch {
            errorMessage = message(for: error)
        }
        await refresh()
    }

    /// Réglages d'écran (mode, résolution fixe, échelle) : persistés, puis appliqués à chaud si la
    /// VM tourne (la fenêtre Écran les reprend d'elle-même, le GPU virtio annonce la taille).
    func updateDisplay(_ name: String, _ change: DisplayChange) async {
        do {
            try await service.updateDisplay(name, change)
            if vms.first(where: { $0.name == name })?.state == .running {
                try await service.applyDisplayLive(name)
            }
        } catch {
            errorMessage = message(for: error)
        }
        await refresh()
    }

    /// Carte son : VM arrêtée, prise en compte au prochain démarrage.
    /// Renvoie le message d'erreur à afficher dans la feuille, `nil` si c'est fait.
    func updateHardware(_ name: String, cpus: UInt32, memoryMib: UInt64, diskGib: UInt64) async -> String? {
        var failure: String?
        do {
            try await service.updateHardware(name, cpus: cpus, memoryMib: memoryMib, diskGib: diskGib)
        } catch {
            failure = message(for: error)
        }
        await refresh()
        return failure
    }

    /// Active le micro dans la VM après l'accord de macOS (revérifié à chaque démarrage : `checkMicAccess`).
    func setMic(_ name: String, _ on: Bool) async {
        if on, await !AVCaptureDevice.requestAccess(for: .audio) {
            errorMessage = String(
                localized: "macOS refuse le micro à Ferrovisor. Autorisez-le dans Réglages Système › Confidentialité et sécurité › Microphone, puis réessayez.")
            return
        }
        do {
            try await service.setMic(name, on)
        } catch {
            errorMessage = message(for: error)
        }
        await refresh()
    }

    func setNested(_ name: String, _ on: Bool) async {
        do {
            try await service.setNested(name, on)
        } catch {
            errorMessage = message(for: error)
        }
        await refresh()
    }

    func setAudio(_ name: String, _ on: Bool) async {
        do {
            try await service.setAudio(name, on)
        } catch {
            errorMessage = message(for: error)
        }
        await refresh()
    }

    /// Haute résolution (Retina) : appliqué tout de suite, puis persisté.
    func setDisplayRetina(_ name: String, _ retina: Bool) async {
        displayModel(for: name).applySettings(resize: nil, retina: retina)
        do {
            try await service.setDisplayRetina(name, retina)
        } catch {
            errorMessage = message(for: error)
        }
        await refresh()
    }

    func delete(_ name: String) async {
        if await run(name, String(localized: "Suppression…"), { try await service.delete(name) }) {
            CoherenceProxies.removeBundles(of: name)
        }
    }

    /// Crée une VM ; renvoie `true` si réussi (les erreurs Rust font foi).
    func create(_ request: CreateVmRequest) async throws {
        let info = try await service.create(request)
        await refresh()
        selection = info.name
    }

    func revealInFinder(_ name: String) {
        NSWorkspace.shared.activateFileViewerSelecting([service.bundleURL(for: name)])
    }
}

/// Brouillon du formulaire « Nouvelle machine virtuelle ».
@MainActor @Observable
final class NewVMDraft {
    var name = "Windows 11"
    var isoURL: URL?
    var cpus = 4
    var memoryGiB = 6.0
    var diskGiB = 64
    /// Installation automatique de Windows (proposée seulement avec une ISO), cochée par défaut.
    var unattended = true
    /// Windows : 3D activée toute seule après l'installation (proposée si ce Mac le permet).
    var gpu3d = true
    /// Système invité : Windows (défaut) ou Linux (étape 16a).
    var isLinux = false
    var linuxSource: LinuxSource = .catalog
    var linuxDistro = "ubuntu"
    /// Catalogue d'images cloud (étape 16b) : liste lue au Rust, image choisie, téléchargement.
    var catalog: [CatalogImage] = []
    var catalogId: String? = "ubuntu-26.04"
    var download: DownloadProgress?
    var downloadToken: CancelToken?
    var linuxUser = linuxSuggestedUsername(macUser: NSUserName())
    var linuxPassword = ""
    /// Bureau graphique installé au premier démarrage (étape 16d) : celui de la distribution.
    var linuxDesktop = false
    var linuxAutologin = true
    /// Reconnaissance de l'ISO Linux choisie (étape 16f) et choix de l'installation automatique.
    var isoInspection: IsoInspection?
    var linuxUnattended = true
    /// Installation automatique Linux demandée et possible avec l'ISO choisie.
    var unattendedLinux: Bool {
        isLinux && linuxSource == .iso && linuxUnattended && isoInspection?.supported == true
    }
    var importing = false
    var creating = false
    var error: String?

    func reset(limits: HostLimits) {
        name = "Windows 11"
        gpu3d = true
        isLinux = false
        linuxSource = .catalog
        linuxDistro = "ubuntu"
        catalogId = "ubuntu-26.04"
        download = nil
        downloadToken = nil
        linuxUser = linuxSuggestedUsername(macUser: NSUserName())
        linuxPassword = ""
        linuxDesktop = false
        linuxAutologin = true
        isoInspection = nil
        linuxUnattended = true
        isoURL = nil
        cpus = min(4, Int(limits.cpus))
        memoryGiB = min(6, Double(max(1, limits.maxVmMemoryMib / 1024)))
        diskGiB = 64
        unattended = true
        importing = false
        creating = false
        error = nil
    }
}
