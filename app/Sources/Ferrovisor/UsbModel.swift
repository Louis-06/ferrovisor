import AppKit
import FerrovisorKit
import IOKit
import Observation

/// Surveille le branchement et le débranchement d'appareils USB sur le Mac (IOKit).
@MainActor
final class UsbWatcher {
    private var port: IONotificationPortRef?
    private var iterators: [io_iterator_t] = []
    private var pending: Task<Void, Never>?
    private let onChange: @MainActor () -> Void

    init(onChange: @escaping @MainActor () -> Void) {
        self.onChange = onChange
        guard let port = IONotificationPortCreate(kIOMainPortDefault) else { return }
        self.port = port
        IONotificationPortSetDispatchQueue(port, .main)
        let refcon = Unmanaged.passUnretained(self).toOpaque()
        for notification in [kIOFirstMatchNotification, kIOTerminatedNotification] {
            var it: io_iterator_t = 0
            let kr = IOServiceAddMatchingNotification(
                port, notification, IOServiceMatching("IOUSBHostDevice"),
                { refcon, iterator in
                    // Vider l'itérateur réarme la notification.
                    while case let service = IOIteratorNext(iterator), service != 0 {
                        IOObjectRelease(service)
                    }
                    guard let refcon else { return }
                    let watcher = Unmanaged<UsbWatcher>.fromOpaque(refcon).takeUnretainedValue()
                    MainActor.assumeIsolated { watcher.fire() }
                }, refcon, &it)
            guard kr == KERN_SUCCESS else { continue }
            iterators.append(it)
            // Les appareils déjà présents sont livrés une première fois : on les vide.
            while case let service = IOIteratorNext(it), service != 0 { IOObjectRelease(service) }
        }
    }

    /// Regroupe les rafales d'événements (un appareil composite en produit plusieurs).
    private func fire() {
        pending?.cancel()
        pending = Task { [onChange] in
            try? await Task.sleep(for: .milliseconds(700))
            if !Task.isCancelled { onChange() }
        }
    }
}

/// État USB de l'interface (thread principal) : liste des appareils du Mac, actions, invite.
@MainActor @Observable
final class UsbModel {
    /// Appareils du Mac (sans annotation de VM).
    var devices: [UsbDeviceInfo] = []
    /// Les mêmes, annotés (connecté, règle) pour chaque VM en marche.
    var perVM: [String: [UsbDeviceInfo]] = [:]
    /// Appareils déjà vus : seuls les suivants déclenchent l'invite.
    @ObservationIgnored private var known: Set<String>?
    @ObservationIgnored private var watcher: UsbWatcher?
    @ObservationIgnored private var promptShowing = false
    @ObservationIgnored weak var model: AppModel?

    func start(model: AppModel) {
        self.model = model
        watcher = UsbWatcher { [weak self] in
            guard let self else { return }
            Task { await self.refresh(prompt: true) }
        }
        Task { await refresh(prompt: false) }
    }

    /// Appareils à montrer pour une VM : annotés si elle tourne.
    func list(for vm: String?) -> [UsbDeviceInfo] {
        vm.flatMap { perVM[$0] } ?? devices
    }

    func refresh(prompt: Bool = false) async {
        guard let model else { return }
        let list = (try? await model.service.usbDevices(vm: nil)) ?? []
        devices = list
        var annotated: [String: [UsbDeviceInfo]] = [:]
        for vm in model.vms where vm.state == .running {
            if let l = try? await model.service.usbDevices(vm: vm.name) { annotated[vm.name] = l }
        }
        perVM = annotated
        let first = known == nil
        let fresh = UsbLogic.newlyPlugged(known: known ?? [], current: list)
        known = Set(list.map(UsbLogic.key))
        if prompt, !first, let device = fresh.first { await offer(device) }
    }

    /// Connecte ou rend l'appareil (case cochée du menu).
    func setConnected(_ on: Bool, device: UsbDeviceInfo, vm: String) async {
        guard let model else { return }
        do {
            if on {
                var unmount = false
                if let text = UsbLogic.unmountPrompt(device) {
                    guard Self.confirm("Démonter « \(device.name) » du Mac ?", text, ok: "Démonter et connecter")
                    else { return }
                    unmount = true
                }
                try await model.service.usbAttach(vm, selector: UsbLogic.selector(device), unmount: unmount)
            } else {
                try await model.service.usbDetach(vm, target: UsbLogic.selector(device))
            }
        } catch {
            model.errorMessage = message(for: error)
        }
        await refresh()
    }

    /// Règle « toujours connecter cet appareil à cette VM ».
    func setAlways(_ on: Bool, device: UsbDeviceInfo, vm: String) async {
        guard let model else { return }
        do {
            let sel = on ? UsbLogic.selector(device) : UsbLogic.hexID(device)
            if on {
                try await model.service.usbRuleAdd(vm, selector: sel)
            } else {
                try await model.service.usbRuleRemove(vm, selector: sel)
            }
        } catch {
            model.errorMessage = message(for: error)
        }
        await refresh()
    }

    /// VM Windows en marche dont la fenêtre Écran a le focus (l'app est active et sa fenêtre
    /// clé porte le nom de la VM).
    private func focusedRunningVM() -> (name: String, window: NSWindow)? {
        guard NSApp.isActive, let window = NSApp.keyWindow, let model else { return nil }
        guard let vm = model.vms.first(where: { $0.name == window.title && $0.state == .running }) else {
            return nil
        }
        return (vm.name, window)
    }

    /// Invite façon Parallels : un appareil vient d'être branché pendant que Windows a le focus.
    private func offer(_ device: UsbDeviceInfo) async {
        guard !promptShowing, let (vm, window) = focusedRunningVM() else { return }
        promptShowing = true
        defer { promptShowing = false }
        let text = UsbLogic.promptText(device, vm: vm)
        let alert = NSAlert()
        alert.messageText = text.title
        alert.informativeText = text.info
        alert.addButton(withTitle: "Connecter à Windows")
        alert.addButton(withTitle: "Garder sur le Mac")
        alert.showsSuppressionButton = true
        alert.suppressionButton?.title = "Toujours connecter cet appareil à cette VM"
        let response = await alert.beginSheetModal(for: window)
        guard response == .alertFirstButtonReturn else { return }
        await setConnected(true, device: device, vm: vm)
        if alert.suppressionButton?.state == .on { await setAlways(true, device: device, vm: vm) }
    }

    static func confirm(_ title: String, _ info: String, ok: String) -> Bool {
        let alert = NSAlert()
        alert.messageText = title
        alert.informativeText = info
        alert.addButton(withTitle: ok)
        alert.addButton(withTitle: "Annuler")
        return alert.runModal() == .alertFirstButtonReturn
    }
}
