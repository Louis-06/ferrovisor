import FerrovisorKit
import SwiftUI

/// Écran supplémentaire d'une VM (`screen` : 1 pour le premier).
struct ExtraScreen: Codable, Hashable {
    let vm: String
    let screen: Int

    static func all(of vm: VmInfo) -> [ExtraScreen] {
        guard vm.extraScreens > 0 else { return [] }
        return (1...Int(vm.extraScreens)).map { ExtraScreen(vm: vm.name, screen: $0) }
    }
}

/// Ouvre les fenêtres des écrans supplémentaires quand l'écran principal s'affiche.
struct ExtraScreensOpener: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openWindow) private var openWindow
    let name: String

    private var live: Bool {
        if case .live = model.displayModel(for: name).phase { true } else { false }
    }

    var body: some View {
        Color.clear.onChange(of: live, initial: true) { _, live in
            guard live, let vm = model.vms.first(where: { $0.name == name }) else { return }
            for extra in ExtraScreen.all(of: vm) { openWindow(id: "extra-screen", value: extra) }
        }
    }
}

/// Fenêtre d'un écran supplémentaire. Elle se ferme quand la VM s'arrête ; fermée à la main, l'écran reste allumé dans l'invité
/// et se rouvre par le menu « Machine ».
struct ExtraScreenWindow: View {
    @Environment(AppModel.self) private var model
    @Environment(\.dismiss) private var dismiss
    let target: ExtraScreen

    var body: some View {
        let dm = model.extraDisplayModel(for: target)
        ZStack {
            Color.black
            if case .live(let display) = dm.phase {
                VMDisplayView(
                    display: display, vmName: title, resizer: dm.resizer, agent: { nil }, extra: true)
                .onAppear { placePointer(display) }
            } else {
                ProgressView().controlSize(.large)
            }
        }
        .frame(minWidth: 480, minHeight: 320)
        .navigationTitle(title)
        .focusedSceneValue(\.vmName, target.vm)
        .background(DisplayKeyObserver(name: target.vm, model: model))
        .windowVisibility(dm.visibility)
        .task {
            let (model, target) = (model, target)
            await dm.run {
                await dm.visibility.waitUntilVisible()
                guard let list = try? await model.service.list() else { return .unavailable }
                guard let vm = list.first(where: { $0.name == target.vm }),
                    vm.state != .stopped, target.screen <= vm.extraScreens
                else { return .missing }
                return .found(vm)
            }
            if !Task.isCancelled { dismiss() }
        }
        .onDisappear { model.closeExtraDisplay(target) }
    }

    private var title: String { String(localized: "\(target.vm) — écran \(target.screen + 1)") }

    private func placePointer(_ display: VMDisplay) {
        guard model.vms.first(where: { $0.name == target.vm })?.isLinux != true else { return }
        display.placesPointer = { [weak model, weak display] x, y in
            MainActor.assumeIsolated {
                guard let display, let agent = model?.agents[target.vm] else { return false }
                return agent.pointerAt(screen: target.screen, x: x, y: y, size: display.size)
            }
        }
    }
}
