import FerrovisorKit
import SwiftUI

extension AppModel {
    func setUsbPorts(_ name: String, _ on: Bool) async {
        do {
            try await service.setUsbPorts(name, on)
        } catch {
            errorMessage = message(for: error)
        }
        await refresh()
    }

    func refreshUsb(_ name: String) async {
        let list = (try? await service.usbDevices(name)) ?? []
        if usbDevices[name] != list { usbDevices[name] = list }
    }

    /// Branche ou rend un appareil ; un seul à la fois (macOS peut afficher une demande d'accord).
    func setUsb(_ name: String, _ device: UsbDeviceInfo, attached: Bool) async {
        guard usbBusy == nil else { return }
        usbBusy = device.id
        do {
            try await service.usbSet(name, device.id, attached: attached)
        } catch {
            errorMessage = message(for: error)
        }
        usbBusy = nil
        await refreshUsb(name)
    }
}

/// Une case par appareil, pour la fiche de la VM et pour la fenêtre de son écran.
struct UsbDeviceToggles: View {
    let name: String
    let model: AppModel

    var body: some View {
        let devices = model.usbDevices[name] ?? []
        if devices.isEmpty {
            Text("Aucun appareil USB ni manette").foregroundStyle(.secondary)
        }
        ForEach(devices, id: \.id) { device in
            Toggle(
                device.name,
                isOn: Binding(
                    get: { device.attached },
                    set: { on in Task { await model.setUsb(name, device, attached: on) } })
            )
            .disabled(!device.available || model.usbBusy != nil)
            .help(help(device))
        }
    }

    private func help(_ device: UsbDeviceInfo) -> LocalizedStringKey {
        if !device.available { return "macOS se réserve cet appareil : il ne peut pas passer dans une VM." }
        if device.disk { return "Le disque quitte le Mac tant que la VM l'utilise. macOS demande votre accord." }
        return "Utilisable dans la VM en marche"
    }
}

/// Section « USB » de la fiche.
struct UsbSection: View {
    let vm: VmInfo
    let model: AppModel
    let editable: Bool
    @State private var visibility = VisibilityGate()

    var body: some View {
        Section("USB") {
            if vm.state == .running && vm.usbPorts {
                UsbDeviceToggles(name: vm.name, model: model)
            } else {
                Toggle(
                    "Manettes, clés et disques USB",
                    isOn: Binding(
                        get: { vm.usbPorts },
                        set: { on in Task { await model.setUsbPorts(vm.name, on) } })
                )
                .disabled(!editable)
                Text("Les appareils se branchent ici quand la VM est en marche.")
                    .font(.callout).foregroundStyle(.secondary).fullText()
            }
        }
        .windowVisibility(visibility)
        .task(id: "usb-\(vm.name)-\(vm.state)") {
            guard vm.state == .running && vm.usbPorts else { return }
            while !Task.isCancelled {
                await visibility.waitUntilVisible()
                if Task.isCancelled { return }
                await model.refreshUsb(vm.name)
                try? await Task.sleep(for: .seconds(3))
            }
        }
    }
}
