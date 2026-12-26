import AppKit
import FerrovisorKit
import SwiftUI

/// Section « Écran » de la fiche d'une VM (étape 20a) : « Ajuster à la fenêtre » ou « Résolution
/// fixe » (liste de résolutions courantes + tailles des écrans du Mac + saisie bornée), haute
/// résolution (Retina) et échelle de l'invité. Les changements sont persistés puis, VM en
/// marche, appliqués à chaud (GPU virtio, agent) ; VM arrêtée, ils servent au prochain démarrage.
struct DisplaySettingsSection: View {
    @Environment(AppModel.self) private var model
    let vm: VmInfo
    let idle: Bool

    @State private var customWidth = ""
    @State private var customHeight = ""
    @State private var customError: String?

    private var fixed: Bool { vm.displayResize == .fixed }
    private var isRunning: Bool { vm.state == .running }

    private var current: PixelSize? {
        guard let w = vm.displayFixedWidth, let h = vm.displayFixedHeight else { return nil }
        return PixelSize(width: Int(w), height: Int(h))
    }

    /// Tailles natives des écrans du Mac, en pixels.
    private var macScreens: [PixelSize] {
        NSScreen.screens.map { s in
            PixelSize(
                width: Int((s.frame.width * s.backingScaleFactor).rounded()),
                height: Int((s.frame.height * s.backingScaleFactor).rounded()))
        }
    }

    private var presets: [PixelSize] {
        let common = commonResolutions().map {
            PixelSize(width: Int($0.width), height: Int($0.height))
        }
        var all = DisplaySettingsLogic.presets(common: common, macScreens: macScreens)
        if let current, !all.contains(current) { all.append(current) }
        return all
    }

    var body: some View {
        Section("Écran") {
            Picker(
                "Résolution",
                selection: Binding(
                    get: { fixed },
                    set: { isFixed in
                        Task {
                            // Premier passage en mode fixe : 1920×1080 si aucune n'est mémorisée.
                            let size = isFixed && current == nil
                                ? PixelSize(width: 1920, height: 1080) : nil
                            await model.updateDisplay(
                                vm.name,
                                DisplaySettingsLogic.change(
                                    resize: isFixed ? .fixed : .auto, size: size))
                        }
                    })
            ) {
                Text("Ajuster à la fenêtre").tag(false)
                Text("Résolution fixe").tag(true)
            }
            .pickerStyle(.segmented)
            .disabled(!idle)
            .onAppear { fillCustom() }

            if fixed {
                Picker(
                    "Taille",
                    selection: Binding(
                        get: { current },
                        set: { size in
                            guard let size else { return }
                            Task {
                                await model.updateDisplay(
                                    vm.name, DisplaySettingsLogic.change(size: size))
                            }
                        })
                ) {
                    ForEach(presets, id: \.description) { s in
                        Text(DisplaySettingsLogic.label(s)).tag(Optional(s))
                    }
                }
                .disabled(!idle)
                HStack {
                    Text("Personnalisée")
                    TextField("Largeur", text: $customWidth).frame(width: 70)
                    Text("×")
                    TextField("Hauteur", text: $customHeight).frame(width: 70)
                    Button("Appliquer") { applyCustom() }
                        .disabled(!idle || customWidth.isEmpty || customHeight.isEmpty)
                }
                .textFieldStyle(.roundedBorder)
                if let customError {
                    Label(customError, systemImage: "exclamationmark.triangle")
                        .foregroundStyle(.orange)
                }
            } else {
                Toggle(
                    "Haute résolution (Retina)",
                    isOn: Binding(
                        get: { vm.displayRetina },
                        set: { on in Task { await model.setDisplayRetina(vm.name, on) } })
                )
                .disabled(!idle)
            }

            Picker(
                "Nombre d'écrans",
                selection: Binding(
                    get: { Int(vm.extraScreens) },
                    set: { extra in Task { await model.setExtraScreens(vm.name, extra) } })
            ) {
                ForEach(0..<3, id: \.self) { Text(verbatim: "\($0 + 1)").tag($0) }
            }
            .disabled(!idle || vm.state != .stopped || vm.suspended)
            .help("Chaque écran a sa fenêtre ; se change VM arrêtée")

            Picker(
                "Échelle de l'invité",
                selection: Binding(
                    get: { vm.displayScalePercent.map(Int.init) },
                    set: { percent in
                        Task {
                            await model.updateDisplay(
                                vm.name,
                                DisplaySettingsLogic.change(
                                    scalePercent: percent, autoScale: percent == nil))
                        }
                    })
            ) {
                Text(DisplaySettingsLogic.scaleLabel(nil)).tag(Int?.none)
                ForEach(DisplaySettingsLogic.scales, id: \.self) { p in
                    Text(DisplaySettingsLogic.scaleLabel(p)).tag(Int?.some(p))
                }
            }
            .disabled(!idle)
            .help("Mise à l'échelle de l'interface dans l'invité (via l'agent Ferrovisor)")

            Text(
                DisplaySettingsLogic.note(
                    fixed: fixed, running: isRunning, gpu3d: vm.displayGpu3d, isLinux: vm.isLinux)
            )
            .font(.callout).foregroundStyle(.secondary).fullText()
        }
    }

    private func fillCustom() {
        if let current, customWidth.isEmpty {
            customWidth = String(current.width)
            customHeight = String(current.height)
        }
    }

    private func applyCustom() {
        switch DisplaySettingsLogic.parseCustom(width: customWidth, height: customHeight) {
        case .success(let size):
            customError = nil
            customWidth = String(size.width)
            customHeight = String(size.height)
            Task {
                await model.updateDisplay(vm.name, DisplaySettingsLogic.change(size: size))
            }
        case .failure(let e):
            customError = e.message
        }
    }
}
