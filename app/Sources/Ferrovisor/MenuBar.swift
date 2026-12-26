import AppKit
import FerrovisorKit
import ServiceManagement
import SwiftUI

/// Icône de la barre des menus : état et commandes des VM, sans ouvrir de fenêtre.
struct MenuBarContent: View {
    let model: AppModel
    @Environment(\.openWindow) private var openWindow

    var body: some View {
        // Un modèle ne démarre pas : il n'a rien à faire ici.
        let vms = model.vms.filter { !$0.template }
        if vms.isEmpty { Text("Aucune VM") }
        ForEach(vms, id: \.name) { vm in
            Menu("\(vm.name) — \(model.pending[vm.name] ?? vm.stateLabel)") {
                if vm.state == .running {
                    Button("Afficher l'écran") { show(vm.name) }
                } else {
                    Button(vm.startLabel) {
                        Task {
                            if await model.start(vm.name) { show(vm.name) } else { openWindow.showMain() }
                        }
                    }
                    .disabled(vm.state != .stopped || !vm.engineNative || model.pending[vm.name] != nil)
                }
                PowerMenu(vm: vm, model: model, offersDiscard: false)
            }
        }
        Divider()
        Button("Ouvrir Ferrovisor") { openWindow.showMain() }
        Button("Quitter Ferrovisor") { NSApp.terminate(nil) }
            .help("Les VM en marche continuent")
    }

    private func show(_ name: String) {
        openWindow(id: "display", value: name)
        NSApp.activate()
    }
}

extension OpenWindowAction {
    /// Ramène la fenêtre principale si elle existe : `openWindow` en créerait une deuxième.
    @MainActor func showMain() {
        let main = NSApp.windows.first { $0.identifier?.rawValue.hasPrefix("main") == true }
        if let main { main.makeKeyAndOrderFront(nil) } else { self(id: "main") }
        NSApp.activate()
    }
}

/// Réglages de la barre des menus et de l'ouverture de session.
@Observable @MainActor
final class MenuBarSettings {
    private static let visibleKey = "menuBarIcon"
    private static let handledKey = "loginStartHandled"

    var visible: Bool {
        didSet { UserDefaults.standard.set(visible, forKey: Self.visibleKey) }
    }

    init() {
        visible = UserDefaults.standard.object(forKey: Self.visibleKey) as? Bool ?? true
    }

    /// L'app s'ouvre avec la session tant qu'une VM le demande (Réglages Système › Général ›
    /// Ouverture). Renvoie faux si l'utilisateur l'a refusée dans les réglages du Mac.
    func syncLoginItem(wanted: Bool) throws -> Bool {
        let item = SMAppService.mainApp
        if wanted {
            if item.status != .enabled { try item.register() }
            return item.status == .enabled
        }
        if item.status == .enabled || item.status == .requiresApproval { try item.unregister() }
        return true
    }

    /// À appeler une fois, au lancement.
    func isLoginLaunch() -> Bool {
        let event = NSAppleEventManager.shared().currentAppleEvent
        let asItem =
            event?.eventID == kAEOpenApplication
            && event?.paramDescriptor(forKeyword: keyAEPropData)?.enumCodeValue == keyAELaunchedAsLogInItem
        let login = LoginStart.consoleLogin()
        let defaults = UserDefaults.standard
        let start = LoginStart.shouldStart(
            asLoginItem: asItem, login: login,
            handled: defaults.object(forKey: Self.handledKey) as? Date, now: .now)
        if start, let login { defaults.set(login, forKey: Self.handledKey) }
        return start
    }
}
