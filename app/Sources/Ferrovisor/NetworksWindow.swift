import FerrovisorKit
import SwiftUI

/// Fenêtre « Réseaux » : liste, création, baux et cartes connectées.
struct NetworksWindow: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openWindow) private var openWindow
    @State private var confirmingDelete = false
    @State private var visibility = VisibilityGate()

    var body: some View {
        @Bindable var ui = model.networkUI
        return HSplitView {
            VStack(alignment: .leading, spacing: 8) {
                List(selection: $ui.selected) {
                    ForEach(ui.networks, id: \.name) { n in
                        VStack(alignment: .leading, spacing: 2) {
                            Text(networkLabel(n.name)).font(.headline)
                            Text(networkSummaryLine(network: n)).font(.caption).foregroundStyle(.secondary)
                        }
                        .tag(n.name)
                    }
                }
                HelperBar()
                HStack {
                    Button {
                        ui.startCreate(existing: ui.networks.map(\.name))
                        Task { await model.loadNetHelper() }
                    } label: {
                        Label("Nouveau…", systemImage: "plus")
                    }
                    .help("Nouveau réseau")
                    Button {
                        openWindow(id: "topology")
                    } label: {
                        Label("Topologie…", systemImage: "point.3.connected.trianglepath.dotted")
                    }
                    .help("Schéma graphique des réseaux, des machines et des liens")
                    Spacer()
                }
                .padding([.horizontal, .bottom], 8)
            }
            .frame(minWidth: 230, idealWidth: 260, maxWidth: 320)

            detailPane
                .frame(minWidth: 560)
        }
        .frame(minWidth: 820, minHeight: 440)
        .windowVisibility(visibility)
        .task {
            await model.loadNetworks()
            await model.loadNetHelper()
            // Baux, compteurs et état du démon : relus tant que la fenêtre est visible.
            while !Task.isCancelled {
                try? await Task.sleep(for: .seconds(2))
                await visibility.waitUntilVisible()
                if Task.isCancelled { return }
                await model.loadNetworks()
            }
        }
        .onChange(of: ui.selected) { _, _ in Task { await model.loadNetworkDetail() } }
        .sheet(
            isPresented: Binding(
                get: { ui.showCreate && ui.sheetOrigin == .standard }, set: { ui.showCreate = $0 })
        ) { CreateNetworkSheet().environment(model) }
        .confirmationDialog(
            "Supprimer le réseau « \(ui.selected ?? "") » ?", isPresented: $confirmingDelete,
            titleVisibility: .visible
        ) {
            Button("Supprimer", role: .destructive) {
                if let n = ui.selected { Task { await model.deleteNetwork(n) } }
            }
        }
    }

    @ViewBuilder private var detailPane: some View {
        let ui = model.networkUI
        if let err = ui.listError {
            Text(err).foregroundStyle(.red).padding()
        } else if let d = ui.detail {
            ScrollView {
                VStack(alignment: .leading, spacing: 14) {
                    Text(networkLabel(d.summary.name)).font(.title2).bold()
                    Text(networkKindExplanation(kind: d.summary.kind)).foregroundStyle(.secondary)
                    if netHelperNeedsHelper(kind: d.summary.kind) {
                        passiveInfo(d)
                    } else {
                        Text(
                            String(localized: "Sous-réseau \(d.summary.subnet) · passerelle \(d.gateway) · DNS \(d.dns)")
                                + (d.daemonRunning ? "" : String(localized: " · démon réseau arrêté (baux enregistrés)"))
                        )
                        .font(.callout)
                        Text("Les VM se résolvent par « nom-de-la-vm.ferrovisor ».").font(.callout).foregroundStyle(.secondary)
                    }

                    HStack {
                        Text(netHelperNeedsHelper(kind: d.summary.kind) ? "Trafic" : "Baux DHCP").font(.headline)
                        Spacer()
                        Button {
                            openWindow(id: "capture", value: CaptureWindowTarget(network: d.summary.name))
                        } label: { Label("Capturer ce réseau…", systemImage: "waveform.path.ecg") }
                    }
                    if !netHelperNeedsHelper(kind: d.summary.kind) && d.leases.isEmpty {
                        Text("Aucun bail.").foregroundStyle(.secondary)
                    }
                    ForEach(d.leases, id: \.mac) { l in
                        HStack {
                            Text(l.ip).monospaced().lineLimit(1).frame(width: 110, alignment: .leading)
                            Text(networkLeaseOwner(vm: l.vm, hostname: l.hostname)).lineLimit(1)
                                .frame(width: 130, alignment: .leading)
                            // Adresse MAC : chasse fixe, jamais coupée en deux lignes.
                            Text(l.mac).monospaced().foregroundStyle(.secondary)
                                .lineLimit(1).fixedSize(horizontal: true, vertical: false)
                            Spacer(minLength: 8)
                            Text(networkExpiryText(expires: l.expires, now: UInt64(Date().timeIntervalSince1970)))
                                .foregroundStyle(.secondary)
                        }
                        .font(.callout)
                    }

                    if !d.summary.reservations.isEmpty {
                        Text("Réservations").font(.headline)
                        ForEach(d.summary.reservations, id: \.mac) { r in
                            HStack {
                                Text(r.ip).monospaced().frame(width: 100, alignment: .leading)
                                Text(r.mac).monospaced().foregroundStyle(.secondary)
                                Spacer()
                                Button("Retirer") {
                                    Task {
                                        await model.removeReservation(mac: r.mac)
                                    }
                                }
                            }
                            .font(.callout)
                        }
                    }
                    if !netHelperNeedsHelper(kind: d.summary.kind) {
                        reserveForm
                        ForwardsSection(network: d.summary)
                    }

                    if !d.cards.isEmpty {
                        Text("Cartes connectées").font(.headline)
                        ForEach(d.cards, id: \.mac) { c in
                            HStack {
                                Text(
                                    "\(c.vm) (carte \(Int(c.nic) + 1)) · \(c.ip ?? String(localized: "sans adresse")) · reçu \(networkBytesText(bytes: c.rxBytes)), émis \(networkBytesText(bytes: c.txBytes))"
                                )
                                Spacer()
                                Button {
                                    openWindow(id: "capture", value: CaptureWindowTarget(vm: c.vm))
                                } label: { Label("Capturer", systemImage: "waveform.path.ecg") }
                                .buttonStyle(.borderless)
                            }
                            .font(.callout)
                        }
                    }

                    let block = networkDeleteBlock(network: d.summary, usedBy: model.vmsUsing(network: d.summary.name))
                    HStack {
                        Button(role: .destructive) {
                            confirmingDelete = true
                        } label: {
                            Label("Supprimer le réseau", systemImage: "trash")
                        }
                        .disabled(block != nil)
                        if let block { Text(block).font(.callout).foregroundStyle(.secondary) }
                    }
                }
                .padding(20)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
        } else {
            Text("Aucun réseau sélectionné.").foregroundStyle(.secondary).padding()
        }
    }

    /// Pont et hôte seul : pas de passerelle Ferrovisor ; état de l'interface réelle et de l'assistant.
    @ViewBuilder private func passiveInfo(_ d: NetworkDetail) -> some View {
        if d.summary.kind == .bridge {
            Text("Pont sur \(d.summary.interface ?? "?") · les VM reçoivent leur adresse du réseau réel (ni DHCP ni NAT de Ferrovisor).")
                .font(.callout)
            if let i = model.networkUI.bridgeInterfaces.first(where: { $0.name == d.summary.interface }),
                let w = netHelperInterfaceWarning(interface: i)
            {
                Label(w, systemImage: i.usb ? "cable.connector" : "exclamationmark.triangle")
                    .font(.callout).foregroundStyle(.secondary)
            }
        } else {
            Text("Hôte seul · le Mac a une adresse sur l'interface vmnet et joint les VM directement ; DHCP de vmnet, pas d'Internet.")
                .font(.callout)
        }
        let up = netHelperUplinkText(uplink: d.uplink)
        if !up.isEmpty {
            Text(up).font(.callout).foregroundStyle(d.uplink?.connected == true ? Color.secondary : Color.orange)
        }
        if let u = d.uplink, u.connected {
            Text("Reçu \(networkBytesText(bytes: u.rxBytes)) · émis \(networkBytesText(bytes: u.txBytes)) · perdues \(u.dropped) trames")
                .font(.callout).foregroundStyle(.secondary)
        }
        if model.networkUI.helper?.ready != true {
            Text("L'assistant réseau doit être installé pour utiliser ce réseau : bouton « Installer l'assistant réseau… » à gauche.")
                .font(.callout).foregroundStyle(.orange)
        }
        Text("Modèles de pare-feu : « tout autoriser » et « coupé » (pas de passerelle Ferrovisor) ; règles personnalisées possibles.")
            .font(.caption).foregroundStyle(.secondary)
    }

    private var reserveForm: some View {
        @Bindable var ui = model.networkUI
        return HStack {
            TextField("MAC (52:54:00:…)", text: $ui.reserveMac).frame(width: 190)
            TextField("Adresse IP", text: $ui.reserveIp).frame(width: 130)
            Button("Réserver") { Task { await model.reserveAddress() } }
                .disabled(ui.reserveMac.isEmpty || ui.reserveIp.isEmpty)
        }
    }
}

/// Feuille « Nouveau réseau ».
struct CreateNetworkSheet: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var ui = model.networkUI
        return VStack(alignment: .leading, spacing: 12) {
            Text("Nouveau réseau").font(.title3).bold()
            TextField("Nom", text: $ui.newName)
            Picker("Type", selection: $ui.newKind) {
                Text(networkKindTitle(kind: .shared)).tag(NetworkKind.shared)
                Text(networkKindTitle(kind: .internal)).tag(NetworkKind.internal)
                Text(networkKindTitle(kind: .isolated)).tag(NetworkKind.isolated)
                Text(networkKindTitle(kind: .bridge)).tag(NetworkKind.bridge)
                Text(networkKindTitle(kind: .hostOnly)).tag(NetworkKind.hostOnly)
            }
            Text(networkKindExplanation(kind: ui.newKind)).font(.callout).foregroundStyle(.secondary)
            if ui.newKind == .isolated {
                Toggle("Serveur DHCP", isOn: $ui.newDhcp)
            }
            if ui.newKind == .bridge {
                Picker("Interface", selection: $ui.newInterface) {
                    Text("Choisir…").tag("")
                    ForEach(ui.bridgeInterfaces, id: \.name) { i in
                        Text(netHelperInterfaceTitle(interface: i)).tag(i.name)
                    }
                }
                if let i = ui.bridgeInterfaces.first(where: { $0.name == ui.newInterface }),
                    let w = netHelperInterfaceWarning(interface: i)
                {
                    Text(w).font(.callout).foregroundStyle(.secondary)
                }
                Toggle("Repli BPF si vmnet échoue (Ethernet filaire seulement)", isOn: $ui.newBpfFallback)
            }
            if netHelperNeedsHelper(kind: ui.newKind) && ui.helper?.ready != true {
                Text("L'assistant réseau n'est pas installé : le réseau se crée, mais ne fonctionnera qu'après son installation.")
                    .font(.callout).foregroundStyle(.orange)
            }
            if ui.newKind != .bridge {
                TextField("Sous-réseau /24 (vide : automatique)", text: $ui.newSubnet)
            }
            if let e = ui.createError { Text(e).foregroundStyle(.red) }
            HStack {
                Spacer()
                Button("Annuler") { ui.showCreate = false }
                Button("Créer") { Task { await model.createNetwork() } }
                    .keyboardShortcut(.defaultAction)
            }
        }
        .padding(20)
        .frame(width: 420)
    }
}


/// Barre d'état de l'assistant réseau privilégié, avec installation et retrait par la demande de
/// mot de passe d'administrateur de macOS.
struct HelperBar: View {
    @Environment(AppModel.self) private var model

    var body: some View {
        @Bindable var ui = model.networkUI
        return VStack(alignment: .leading, spacing: 4) {
            if let h = ui.helper {
                Text(netHelperTitle(status: h)).font(.caption).bold()
                if let n = netHelperSandboxNote(status: h) { Text(n).font(.caption).foregroundStyle(.orange) }
            }
            if let m = ui.helperMessage { Text(m).font(.caption).foregroundStyle(.secondary).lineLimit(6) }
            HStack {
                Button(ui.helper?.state == "outdated" ? "Mettre à jour l'assistant…" : "Installer l'assistant réseau…") {
                    ui.confirmInstallHelper = true
                }
                .disabled(ui.helperBusy || ui.helper?.state == "ready")
                if ui.helper?.state != "not_installed" {
                    Button("Désinstaller…") { ui.confirmUninstallHelper = true }.disabled(ui.helperBusy)
                }
                if ui.helperBusy { ProgressView().controlSize(.small) }
            }
            .font(.caption)
        }
        .padding(.horizontal, 8)
        .frame(maxWidth: .infinity, alignment: .leading)
        .alert("Installer l'assistant réseau ?", isPresented: $ui.confirmInstallHelper) {
            Button("Continuer") { Task { await model.installNetHelper() } }
            Button("Annuler", role: .cancel) {}
        } message: {
            Text(netHelperExplanation())
        }
        .alert("Désinstaller l'assistant réseau ?", isPresented: $ui.confirmUninstallHelper) {
            Button("Désinstaller", role: .destructive) { Task { await model.uninstallNetHelper() } }
            Button("Annuler", role: .cancel) {}
        } message: {
            Text("Les réseaux en pont et hôte seul cesseront de fonctionner jusqu'à la réinstallation. macOS demandera votre mot de passe administrateur.")
        }
    }
}
