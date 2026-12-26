import FerrovisorKit
import SwiftUI

extension VmInfo {
    /// État affiché : la pause et la suspension passent avant l'état du moteur.
    var stateLabel: String {
        if template { return String(localized: "Modèle") }
        if suspended { return String(localized: "Suspendue") }
        if paused { return String(localized: "En pause") }
        return state.label
    }

    var stateColor: Color { suspended || paused ? .yellow : state.color }

    var cloneLabel: String {
        template ? String(localized: "Nouvelle VM à partir du modèle…") : String(localized: "Cloner…")
    }

    /// Verbe du démarrage : une VM suspendue reprend où elle en était.
    var startLabel: String {
        suspended ? String(localized: "Reprendre") : String(localized: "Démarrer")
    }
}

/// Marche, pause et arrêt d'une VM, communs au clic droit, au menu « Machine », au bouton
/// « Arrêter » et à la barre des menus.
struct PowerMenu: View {
    let vm: VmInfo
    let model: AppModel
    /// Le menu « Machine » a déjà sa commande d'arrêt.
    var offersStop = true
    /// La confirmation s'affiche dans la fenêtre principale.
    var offersDiscard = true
    @Environment(\.openWindow) private var openWindow

    private var idle: Bool { model.pending[vm.name] == nil }

    var body: some View {
        Group {
            if vm.state == .running {
                if vm.paused {
                    Button("Reprendre") { Task { await model.unpause(vm.name) } }
                } else {
                    Button("Mettre en pause") { Task { await model.pause(vm.name) } }
                        .help("La VM se fige et garde sa mémoire ; elle ne survit pas à un redémarrage du Mac")
                }
                Button("Suspendre") { Task { await model.suspend(vm.name) } }
                    .help("La mémoire est enregistrée sur le disque et la VM s'éteint ; elle reprendra où elle en était")
                if offersStop {
                    Button("Éteindre proprement") { Task { await model.stop(vm.name, force: false) } }
                }
            } else if vm.suspended, offersDiscard {
                Button("Abandonner l'état suspendu…", role: .destructive) {
                    model.discarding = vm.name
                    openWindow.showMain()
                }
            }
        }
        .disabled(!idle)
    }
}

/// VM ordinaire → modèle, et retour. Rien n'est copié ni effacé.
struct TemplateButton: View {
    let vm: VmInfo
    let model: AppModel

    var body: some View {
        Button(vm.template ? "Retransformer en VM" : "Transformer en modèle") {
            Task { await model.setTemplate(vm.name, !vm.template) }
        }
        .help(
            vm.template
                ? "La VM pourra de nouveau démarrer"
                : "La VM ne démarrera plus et servira à en créer d'autres"
        )
        .disabled(
            model.pending[vm.name] != nil || vm.state != .stopped || vm.suspended || !vm.engineNative)
    }
}
