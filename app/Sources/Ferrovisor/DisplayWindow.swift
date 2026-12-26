import AppKit
import FerrovisorKit
import Observation
import SwiftUI

/// État de la connexion à l'écran d'une VM (thread principal).
@MainActor @Observable
final class DisplayModel {
    /// Fenêtre Écran non visible : le suivi de la VM est suspendu.
    @ObservationIgnored let visibility = VisibilityGate()
    enum Waiting {
        /// VM arrêtée (`afterStop` : elle vient de s'arrêter pendant l'affichage).
        case stopped(afterStop: Bool)
        case starting
        /// VM en cours, socket pas encore (ou plus) joignable.
        case connecting
        /// VM en cours sans écran dans l'app.
        case noScreen(String)
        /// La VM n'existe pas (ou plus) : fenêtre restaurée d'une session précédente.
        case notFound
    }

    /// Résultat d'une recherche de la VM.
    enum Lookup {
        case found(VmInfo)
        /// La liste des VM a pu être lue et ne contient pas cette VM.
        case missing
        /// Lecture impossible (erreur transitoire) : on réessaie.
        case unavailable
    }

    enum Phase {
        case waiting(Waiting)
        case live(VMDisplay)
    }

    let name: String
    /// Écran affiché : 0 pour le principal.
    let screen: Int
    var phase: Phase = .waiting(.starting)
    /// Mode clavier affiché par le menu « Clavier » (la source de vérité est la configuration).
    var keyboardMode: KeyboardMode = .translate
    /// Réglages d'affichage (la source de vérité est la configuration de la VM).
    var resizeMode: DisplayResize = .auto
    var retina = true
    /// Résolution imposée et échelle choisie dans les réglages (étape 20a).
    var target = DisplaySettingsLogic.Target(fixedSize: nil, scalePercent: nil)
    /// ⌘C, ⌘V… envoyés comme Ctrl+C, Ctrl+V… (préférence de l'app, activée par défaut).
    var commandToControl = KeyboardForwarder.commandToControl
    let resizer: DisplayResizeController
    /// Après un changement local, les valeurs relues de la configuration sont ignorées un
    /// instant (le temps que l'écriture soit visible), pour éviter un va-et-vient.
    @ObservationIgnored private var settingsLockedUntil = Date.distantPast

    init(name: String, screen: Int = 0, resizer: DisplayResizeController) {
        self.name = name
        self.screen = screen
        self.resizer = resizer
    }

    /// Boucle de la fenêtre : attend la VM, se connecte à son écran, surveille son arrêt puis
    /// repart en attente, tant que la tâche n'est pas annulée (fermeture de la fenêtre).
    /// `lookup` renvoie l'état courant de la VM. Si la VM n'existe pas, affiche
    /// « Machine virtuelle introuvable » et s'arrête (plus aucune interrogation).
    func run(lookup: @escaping @Sendable () async -> Lookup) async {
        let (name, screen) = (name, screen)
        var wasLive = false
        var failures = 0
        while !Task.isCancelled {
            let info: VmInfo?
            switch await lookup() {
            case .found(let i):
                info = i
                keyboardMode = i.keyboardMode
                if Date() >= settingsLockedUntil {
                    applySettings(
                        // La résolution fixe ne vaut que pour l'écran principal.
                        resize: screen == 0 ? i.displayResize : .auto, retina: i.displayRetina,
                        target: screen > 0 ? nil : DisplaySettingsLogic.target(
                            fixedWidth: i.displayFixedWidth,
                            fixedHeight: i.displayFixedHeight,
                            scalePercent: i.displayScalePercent),
                        local: false)
                }
            case .unavailable: info = nil
            case .missing:
                phase = .waiting(.notFound)
                return
            }
            switch info?.state {
            case .running:
                if let d = try? await Task.detached(operation: { try VMDisplay.open(name, screen: screen) })
                    .value
                {
                    failures = 0
                    wasLive = true
                    d.keyboardMode = info?.keyboardMode ?? .translate
                    phase = .live(d)
                    resizer.attach(d)
                    while !Task.isCancelled && !d.isClosed {
                        try? await Task.sleep(for: .milliseconds(300))
                    }
                    resizer.detach()
                    d.close()
                    if Task.isCancelled { return }
                    phase = .waiting(.stopped(afterStop: true))
                } else {
                    failures += 1
                    phase =
                        failures < 6
                        ? .waiting(.connecting)
                        : .waiting(
                            .noScreen(
                                String(localized: "Écran indisponible : la VM tourne mais son écran ne répond pas. Arrêtez-la puis redémarrez-la pour l'afficher ici.")
                            ))
                }
            case .starting, .stopping:
                phase = .waiting(.starting)
            default:
                failures = 0
                phase = .waiting(.stopped(afterStop: wasLive))
            }
            try? await Task.sleep(for: .seconds(1))
        }
    }

    /// Applique le mode clavier à l'écran ouvert (effet immédiat).
    func applyKeyboardMode(_ mode: KeyboardMode) {
        keyboardMode = mode
        if case .live(let d) = phase { d.keyboardMode = mode }
    }

    /// Applique les réglages d'affichage (`nil` : inchangé) ; `local` : changement de
    /// l'utilisateur, qui prime sur la configuration relue pendant 2 s.
    func applySettings(
        resize: DisplayResize?, retina: Bool?, target: DisplaySettingsLogic.Target? = nil,
        local: Bool = true
    ) {
        if let resize { resizeMode = resize }
        if let retina { self.retina = retina }
        if let target { self.target = target }
        if local { settingsLockedUntil = Date().addingTimeInterval(2) }
        resizer.setSettings(
            auto: resizeMode == .auto, retina: self.retina, fixedSize: self.target.fixedSize,
            scalePercent: self.target.scalePercent)
    }

    func close() {
        resizer.detach()
        if case .live(let d) = phase { d.close() }
    }
}

/// Windows sans image depuis une minute : sa récupération n'a ni l'écran ni le clavier de la VM, elle attendrait pour toujours.
private struct NoImageHint: View {
    let display: VMDisplay
    let connected: () -> Bool
    @State private var waited = 0

    var body: some View {
        VStack(spacing: 10) {
            if waited >= 60 {
                Text("Windows n'affiche rien").font(.title3.weight(.semibold))
                Text(
                    "Il répare peut-être son démarrage, sur un écran que la VM ne peut pas montrer. Patientez quelques minutes, puis forcez l'arrêt et redémarrez."
                )
                .multilineTextAlignment(.center).frame(maxWidth: 420)
            }
        }
        .foregroundStyle(.white)
        .allowsHitTesting(false)
        .task {
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(5))
                // 640 × 480 : taille annoncée par `fv-vmm` tant que Windows n'a pas d'écran.
                let blank = display.frameState.size == PixelSize(width: 640, height: 480)
                waited = blank && !connected() ? waited + 5 : 0
            }
        }
    }
}

/// Nom de la VM de la fenêtre « Écran » active (pour le menu « Machine »).
struct FocusedVMKey: FocusedValueKey {
    typealias Value = String
}

extension FocusedValues {
    var vmName: String? {
        get { self[FocusedVMKey.self] }
        set { self[FocusedVMKey.self] = newValue }
    }
}

/// Fenêtre « Écran » d'une VM.
struct DisplayWindow: View {
    @Environment(AppModel.self) private var model
    let name: String

    var body: some View {
        let dm = model.displayModel(for: name)
        ZStack {
            Color.black
            switch dm.phase {
            case .live(let display):
                VMDisplayView(
                    display: display, vmName: name, resizer: dm.resizer,
                    agent: { [weak model] in model?.agents[name] })
                if model.vms.first(where: { $0.name == name })?.isLinux == false {
                    NoImageHint(display: display, connected: { model.agents[name]?.isConnected == true })
                }
                if model.vms.first(where: { $0.name == name })?.paused == true {
                    // Le voile prend les clics : l'invité figé ne répondrait pas.
                    Color.black.opacity(0.55).contentShape(Rectangle())
                    VStack(spacing: 14) {
                        Text("Machine virtuelle en pause").font(.title2.weight(.semibold))
                        Button("Reprendre", systemImage: "play.fill") {
                            Task { await model.unpause(name) }
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.large)
                        .disabled(model.pending[name] != nil)
                    }
                    .padding(28)
                    .background(.background, in: .rect(cornerRadius: 14))
                }
            case .waiting(let reason):
                waiting(reason)
            }
        }
        .frame(minWidth: 480, minHeight: 320)
        .navigationTitle(name)
        .toolbar {
            ToolbarItem {
                Menu {
                    Picker(
                        "Clavier",
                        selection: Binding(
                            get: { dm.keyboardMode },
                            set: { mode in Task { await model.setKeyboardMode(name, mode) } })
                    ) {
                        Text("Traduire les caractères (recommandé)").tag(KeyboardMode.translate)
                        Text("Positions physiques").tag(KeyboardMode.physical)
                    }
                    .pickerStyle(.inline)
                    Toggle(
                        "⌘ = Ctrl pour les raccourcis (⌘C, ⌘V, ⌘A…)",
                        isOn: Binding(
                            get: { dm.commandToControl },
                            set: { on in
                                dm.commandToControl = on
                                KeyboardForwarder.commandToControl = on
                            }))
                } label: {
                    Label("Clavier", systemImage: "keyboard")
                }
                .help("Clavier : traduction des caractères Mac vers la disposition de Windows")
            }
            if model.vms.first(where: { $0.name == name })?.usbPorts == true {
                ToolbarItem {
                    Menu {
                        UsbDeviceToggles(name: name, model: model)
                    } label: {
                        Label("USB", systemImage: "cable.connector")
                    }
                    .help("Manettes, clés et disques USB à donner à la VM")
                    .task(id: name) {
                        while !Task.isCancelled {
                            await dm.visibility.waitUntilVisible()
                            if Task.isCancelled { return }
                            await model.refreshUsb(name)
                            try? await Task.sleep(for: .seconds(3))
                        }
                    }
                }
            }
            ToolbarItem {
                Menu {
                    Toggle(
                        "Ajuster à la fenêtre",
                        isOn: Binding(
                            get: { dm.resizeMode == .auto },
                            set: { on in
                                Task { await model.setDisplayResize(name, on ? .auto : .fixed) }
                            }))
                    Toggle(
                        "Haute résolution (Retina)",
                        isOn: Binding(
                            get: { dm.retina },
                            set: { on in Task { await model.setDisplayRetina(name, on) } })
                    )
                    .disabled(dm.resizeMode != .auto)
                } label: {
                    Label("Affichage", systemImage: "display")
                }
                .help("Affichage : la résolution de la VM suit la fenêtre, en haute résolution")
            }
        }
        .focusedSceneValue(\.vmName, name)
        // Suivi de la fenêtre clé pour les menus (la valeur focalisée disparaît quand le clavier est
        // rendu au Mac) et suivi de la visibilité, qui suspend le sondage de la VM.
        .background(DisplayKeyObserver(name: name, model: model))
        .windowVisibility(dm.visibility)
        .task {
            let model = model
            let service = model.service
            let coherence = model.coherence
            await dm.run {
                // En Cohérence, la fenêtre Écran est masquée mais son suivi doit continuer.
                if await coherence.activeVM != name { await dm.visibility.waitUntilVisible() }
                // La liste du modèle suffit ; une VM qu'elle ne connaît pas encore est relue.
                if let vm = await model.vms.first(where: { $0.name == name }) { return .found(vm) }
                guard let list = try? await service.list() else { return .unavailable }
                return list.first { $0.name == name }.map { .found($0) } ?? .missing
            }
        }
        .onDisappear { model.closeDisplay(name) }
        .background(ExtraScreensOpener(name: name))
    }

    @ViewBuilder
    private func waiting(_ reason: DisplayModel.Waiting) -> some View {
        VStack(spacing: 14) {
            switch reason {
            case .stopped(let afterStop):
                let vm = model.vms.first { $0.name == name }
                Text(
                    vm?.suspended == true
                        ? "Machine virtuelle suspendue"
                        : afterStop ? "Machine virtuelle arrêtée" : "En attente du démarrage de la VM…"
                )
                    .font(.title2.weight(.semibold))
                if let label = model.pending[name] {
                    HStack(spacing: 8) {
                        ProgressView().controlSize(.small)
                        Text(label)
                    }
                } else {
                    Button(vm?.startLabel ?? String(localized: "Démarrer"), systemImage: "play.fill") {
                        Task { await model.start(name) }
                    }
                    .buttonStyle(.borderedProminent)
                    .controlSize(.large)
                }
            case .starting:
                ProgressView().controlSize(.large)
                Text("En attente du démarrage de la VM…")
            case .connecting:
                ProgressView().controlSize(.large)
                Text("Connexion à l'écran…")
            case .notFound:
                Image(systemName: "questionmark.folder").font(.largeTitle)
                Text("Machine virtuelle introuvable").font(.title2.weight(.semibold))
                Text("« \(name) » n'existe pas ou plus.").foregroundStyle(.white.opacity(0.6))
            case .noScreen(let message):
                Image(systemName: "exclamationmark.triangle").font(.largeTitle)
                Text(message).multilineTextAlignment(.center)
            }
        }
        .foregroundStyle(.white.opacity(0.9))
        .padding(24)
    }
}

/// Signale au modèle quand la fenêtre Écran de `name` devient ou cesse d'être la fenêtre clé.
struct DisplayKeyObserver: NSViewRepresentable {
    let name: String
    let model: AppModel

    func makeNSView(context: Context) -> NSView {
        let view = KeyObserverView()
        view.name = name
        view.model = model
        return view
    }

    func updateNSView(_ nsView: NSView, context: Context) {}

    @MainActor
    final class KeyObserverView: NSView {
        var name = ""
        weak var model: AppModel?
        private var tokens: [NSObjectProtocol] = []
        private var registered: Int?

        override func viewDidMoveToWindow() {
            super.viewDidMoveToWindow()
            detach()
            guard let window, let model else { return }
            let id = ObjectIdentifier(window).hashValue
            registered = id
            model.displayWindowAppeared(id, vm: name, isKey: window.isKeyWindow)
            let center = NotificationCenter.default
            tokens.append(
                center.addObserver(forName: NSWindow.didBecomeKeyNotification, object: window, queue: .main) {
                    [weak model] _ in
                    MainActor.assumeIsolated { model?.displayWindowBecameKey(id) }
                })
            tokens.append(
                center.addObserver(forName: NSWindow.didResignKeyNotification, object: window, queue: .main) {
                    [weak model] _ in
                    MainActor.assumeIsolated { model?.displayWindowResignedKey(id) }
                })
            tokens.append(
                center.addObserver(forName: NSWindow.willCloseNotification, object: window, queue: .main) {
                    [weak model] _ in
                    MainActor.assumeIsolated { model?.displayWindowClosed(id) }
                })
        }

        private func detach() {
            for t in tokens { NotificationCenter.default.removeObserver(t) }
            tokens = []
            if let id = registered { model?.displayWindowClosed(id) }
            registered = nil
        }
    }
}
