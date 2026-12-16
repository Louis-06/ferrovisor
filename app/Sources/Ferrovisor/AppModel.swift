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
    /// Samba (Homebrew) installé : nécessaire au dossier partagé.
    var sambaInstalled = true
    /// Avertissement sur le dossier partagé (Samba absent, redémarrage nécessaire), par VM.
    var shareHint: [String: String] = [:]
    /// Message d'aide affiché après l'attache du média des outils, par nom de VM.
    var toolsHint: [String: String] = [:]
    var errorMessage: String?
    var toolChecks: [ToolCheck] = []
    var showNewVM = false
    /// Confirmation de suppression (état porté par le modèle faute de @State, voir FerrovisorApp).
    var confirmingDelete = false
    let draft = NewVMDraft()
    /// État de la fenêtre « Instantanés » et de la feuille « Cloner… ».
    let snapshotUI = SnapshotUI()
    let cloneUI = CloneUI()
    /// Feuille « Convertir le moteur… » (phase 11).
    let convertUI = ConvertUI()
    /// Sauvegarde laissée par une conversion de moteur, par VM (nil : aucune).
    var conversionBackups: [String: ConversionBackupInfo?] = [:]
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
    @ObservationIgnored var resizePaths: [String: ResizePath] = [:]
    /// Surface maximale (pixels) apprise par VM après le refus d'une taille trop grande (pilote 2D).
    @ObservationIgnored var resizeLimits: [String: Int] = [:]

    /// Sessions d'affichage ouvertes, par nom de VM (une fenêtre « Écran » chacune).
    @ObservationIgnored private var displayModels: [String: DisplayModel] = [:]

    /// VM dont la finalisation d'installation a déjà été tentée (une seule fois par passage en
    /// `finalizing`, jamais de boucle si elle échoue).
    @ObservationIgnored private var finishTried: Set<String> = []

    /// VM en marche au dernier rafraîchissement (le menu USB est mis à jour quand ça change).
    @ObservationIgnored private var lastRunning: Set<String> = []

    let service = VmService()
    /// Périphériques USB du Mac (phase 9).
    let usb = UsbModel()
    let limits: HostLimits
    /// Mode Cohérence (fenêtres de Windows sur le bureau du Mac).
    let coherence = CoherenceController()

    init() {
        limits = service.hostLimits()
        coherence.model = self
        usb.start(model: self)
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

    /// Une erreur doit s'afficher dans la fenêtre que l'utilisateur regarde : la fenêtre Écran clé
    /// quand il y en a une (sinon l'alerte, posée sur la liste, restait invisible derrière).
    func shouldShowError(inDisplay vm: String?) -> Bool {
        errorMessage != nil && keyDisplayVM == vm
    }

    func openNewVM() {
        draft.reset(limits: limits)
        showNewVM = true
    }

    var missingTools: [ToolCheck] { toolChecks.filter { !$0.ok } }

    var selectedVM: VmInfo? { vms.first { $0.name == selection } }

    func loadDoctor() async {
        toolChecks = await service.doctor()
    }

    func refresh() async {
        do {
            let list = try await service.list()
            vms = list
            let runningNow = Set(list.filter { $0.state == .running }.map(\.name))
            if runningNow != lastRunning {
                lastRunning = runningNow
                Task { await usb.refresh() }
            }
            sambaInstalled = service.sambaInstalled()
            syncAgents()
            finishInstallations(list)
            if let sel = selection, !list.contains(where: { $0.name == sel }) {
                selection = nil
            }
        } catch {
            errorMessage = message(for: error)
        }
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

    func finishInstall(_ name: String) async {
        await run(name, InstallProgress.finalizingLabel) { try await service.finishInstall(name) }
    }

    /// Un lien d'agent par VM en marche ; fermé quand la VM s'arrête ou disparaît.
    private func syncAgents() {
        for vm in vms where vm.state == .running {
            let agent = agents[vm.name] ?? AgentModel(name: vm.name, clipboardEnabled: vm.clipboardSharing)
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

    /// Partage `url` avec la VM (persisté) ; si Windows tourne avec l'agent et que la redirection
    /// SMB existe déjà, le lecteur est remonté tout de suite.
    func setShare(_ name: String, url: URL, readOnly: Bool) async {
        let letter = vms.first { $0.name == name }?.shareDriveLetter ?? "Z"
        do {
            let ch = try await service.setShare(name, path: url.path, readOnly: readOnly)
            shareHint[name] = Self.shareHintText(ch)
            if !ch.restartNeeded { agents[name]?.remountShare(letter: letter) }
        } catch {
            errorMessage = message(for: error)
        }
        await refresh()
    }

    /// Retire le dossier partagé et démonte le lecteur dans Windows s'il est connecté.
    func clearShare(_ name: String) async {
        let letter = vms.first { $0.name == name }?.shareDriveLetter ?? "Z"
        agents[name]?.unmountShare(letter: letter)
        shareHint[name] = nil
        do {
            _ = try await service.clearShare(name)
        } catch {
            errorMessage = message(for: error)
        }
        await refresh()
    }

    /// Choix du dossier à partager (le dossier personnel est proposé par défaut).
    func chooseShareFolder(_ name: String) async {
        guard let vm = vms.first(where: { $0.name == name }) else { return }
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.allowsMultipleSelection = false
        panel.canCreateDirectories = true
        panel.prompt = "Partager"
        panel.message = "Dossier du Mac à partager avec Windows (lecteur \(vm.shareDriveLetter):)"
        panel.directoryURL = vm.shareFolder.map { URL(fileURLWithPath: $0, isDirectory: true) }
            ?? FileManager.default.homeDirectoryForCurrentUser
        guard panel.runModal() == .OK, let url = panel.url else { return }
        await setShare(name, url: url, readOnly: vm.shareReadOnly)
    }

    /// Lecture seule : modifie le partage existant.
    func setShareReadOnly(_ name: String, _ readOnly: Bool) async {
        guard let vm = vms.first(where: { $0.name == name }), let folder = vm.shareFolder else { return }
        await setShare(name, url: URL(fileURLWithPath: folder, isDirectory: true), readOnly: readOnly)
    }

    static func shareHintText(_ ch: ShareChange) -> String? {
        if ch.sambaMissing {
            return "Installez Samba : brew install samba (le dossier ne sera pas partagé sans lui)."
        }
        if ch.restartNeeded {
            return "Redémarrez la VM pour activer le partage (QEMU ne l'ajoute pas à chaud)."
        }
        return nil
    }

    /// Arrête Windows par l'agent s'il est connecté, sinon par ACPI.
    func shutdownWindows(_ name: String) async {
        if agents[name]?.shutdown(reboot: false) == true { return }
        await stop(name, force: false)
    }

    /// Redémarre Windows (nécessite l'agent).
    func rebootWindows(_ name: String) {
        agents[name]?.shutdown(reboot: true)
    }

    // MARK: Accélération 3D (expérimental)

    /// Pourquoi la 3D est indisponible (QEMU 3D absent), `nil` si possible.
    var gpu3dUnavailableReason: String? { service.gpu3dUnavailableReason() }

    /// État Secure Boot par VM (rafraîchi à l'affichage de la fiche et après un changement).
    var secureBoot: [String: SecureBootInfo] = [:]

    func refreshSecureBoot(_ name: String) async {
        if let info = try? await service.secureBootInfo(name) { secureBoot[name] = info }
    }

    /// Active ou coupe Secure Boot (VM arrêtée) ; refusé par le cœur si la 3D est utilisée.
    func setSecureBoot(_ name: String, _ enabled: Bool) async {
        await run(name, enabled ? "Activation de Secure Boot…" : "Désactivation de Secure Boot…") {
            try await service.setSecureBoot(name, enabled)
        }
        await refreshSecureBoot(name)
    }

    /// Message de la dernière opération sur le pilote 3D, par VM.
    var gpuDriverMessage: [String: String] = [:]

    /// Active la 3D (VM arrêtée). La désactivation passe par `disableGpu3d` quand le pilote est
    /// installé dans Windows.
    func setGpu3d(_ name: String, _ enabled: Bool) async {
        await run(name, enabled ? "Activation de la 3D…" : "Retour à l'affichage 2D…") {
            try await service.setDisplayGpu3d(name, enabled)
        }
    }

    /// Installe le pilote 3D dans Windows (agent connecté) : certificat, mode test, pilote, puis
    /// redémarrage de Windows. `testsigning` : l'utilisateur a confirmé l'activation du mode test.
    func installGpuDriver(_ name: String, testsigning: Bool) async {
        guard let client = agents[name]?.gpuClient else {
            errorMessage = "L'agent Ferrovisor n'est pas connecté : démarrez Windows et attendez l'agent."
            return
        }
        gpuDriverMessage[name] = nil
        await run(name, "Installation du pilote 3D dans Windows… (quelques minutes)") {
            let r = try await Task.detached { try client.installGpuDriver(testsigning: testsigning) }.value
            gpuDriverMessage[name] = r.message
            if !r.ok { errorMessage = "Pilote 3D : \(r.message)" }
            else if r.rebootRequired { rebootWindows(name) }
        }
    }

    /// Désinstalle le pilote 3D (agent connecté), arrête Windows puis repasse la VM en 2D.
    func disableGpu3d(_ name: String) async {
        guard let client = agents[name]?.gpuClient else {
            errorMessage = "Pour revenir au 2D, démarrez la VM, attendez l'agent, puis relancez cette action."
            return
        }
        gpuDriverMessage[name] = nil
        await run(name, "Désinstallation du pilote 3D… (quelques minutes)") {
            let r = try await Task.detached { try client.uninstallGpuDriver(testsigning: false) }.value
            gpuDriverMessage[name] = r.message
            guard r.ok else {
                errorMessage = "Pilote 3D : \(r.message)"
                return
            }
            _ = agents[name]?.shutdown(reboot: false)
            for _ in 0..<60 {
                try await Task.sleep(for: .seconds(2))
                await refresh()
                if vms.first(where: { $0.name == name })?.state == .stopped { break }
            }
            try await service.setDisplayGpu3d(name, false)
        }
    }

    func run(_ name: String, _ label: String, _ work: () async throws -> Void) async {
        pending[name] = label
        defer { pending[name] = nil }
        do {
            try await work()
        } catch {
            errorMessage = message(for: error)
        }
        await refresh()
    }

    /// Démarre la VM ; renvoie `true` si le démarrage a réussi.
    @discardableResult
    func start(_ name: String) async -> Bool {
        var ok = false
        finishTried.remove(name)
        await run(name, "Démarrage… appui automatique sur la touche de boot") {
            try await service.start(name)
            ok = true
        }
        return ok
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

    func closeDisplay(_ name: String) {
        displayModels.removeValue(forKey: name)?.close()
    }

    func stop(_ name: String, force: Bool) async {
        await run(name, force ? "Arrêt forcé…" : "Arrêt en cours…") {
            try await service.stop(name, force: force)
        }
    }

    func eject(_ name: String) async {
        await run(name, "Éjection de l'ISO…") { try await service.eject(name) }
    }

    /// Attache le média des outils ; renvoie `true` si réussi. Le premier appel télécharge
    /// ~880 Mo (virtio-win), d'où le libellé détaillé.
    @discardableResult
    func attachTools(_ name: String) async -> Bool {
        var ok = false
        await run(
            name,
            "Préparation du média des outils… (le premier téléchargement pèse ~880 Mo)"
        ) {
            try await service.attachTools(name)
            ok = true
        }
        if ok { toolsHint[name] = Self.toolsHintText }
        return ok
    }

    func detachTools(_ name: String) async {
        toolsHint[name] = nil
        await run(name, "Retrait du média des outils…") { try await service.detachTools(name) }
    }

    static let toolsHintText = "Dans Windows, ouvrez le lecteur FV_TOOLS et lancez Installer.cmd."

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
        await run(name, "Suppression…") { try await service.delete(name) }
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
    /// Moteur : automatique par défaut (natif, sauf option que seul QEMU gère).
    var engine: EngineChoice = .auto
    /// Installation automatique de Windows (proposée seulement avec une ISO), cochée par défaut.
    var unattended = true
    var importing = false
    var creating = false
    var error: String?

    func reset(limits: HostLimits) {
        name = "Windows 11"
        isoURL = nil
        cpus = min(4, Int(limits.cpus))
        memoryGiB = min(6, Double(max(1, limits.maxVmMemoryMib / 1024)))
        diskGiB = 64
        engine = .auto
        unattended = true
        importing = false
        creating = false
        error = nil
    }
}
