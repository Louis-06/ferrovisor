import FerrovisorKit
import SwiftUI

/// Fenêtre « Réseaux » : liste, création, baux et cartes connectées.
struct NetworksWindow: View {
    @Environment(AppModel.self) private var model
    @Environment(\.openWindow) private var openWindow
    @State private var confirmingDelete = false

    var body: some View {
        @Bindable var ui = model.networkUI
        return HSplitView {
            VStack(alignment: .leading, spacing: 8) {
                List(selection: $ui.selected) {
                    ForEach(ui.networks, id: \.name) { n in
                        VStack(alignment: .leading, spacing: 2) {
                            Text(n.name).font(.headline)
                            Text(NetworkLogic.summary(n)).font(.caption).foregroundStyle(.secondary)
                        }
                        .tag(n.name)
                    }
                }
                HStack {
                    Button {
                        ui.startCreate(existing: ui.networks.map(\.name))
                    } label: {
                        Label("Nouveau réseau…", systemImage: "plus")
                    }
                    Spacer()
                }
                .padding([.horizontal, .bottom], 8)
            }
            .frame(minWidth: 230, idealWidth: 260, maxWidth: 320)

            detailPane
                .frame(minWidth: 560)
        }
        .frame(minWidth: 820, minHeight: 440)
        .task { await model.loadNetworks() }
        .onChange(of: ui.selected) { _, _ in Task { await model.loadNetworkDetail() } }
        .sheet(isPresented: $ui.showCreate) { CreateNetworkSheet().environment(model) }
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
                    Text(d.summary.name).font(.title2).bold()
                    Text(NetworkLogic.kindExplanation(d.summary.kind)).foregroundStyle(.secondary)
                    Text(
                        "Sous-réseau \(d.summary.subnet) · passerelle \(d.gateway) · DNS \(d.dns)"
                            + (d.daemonRunning ? "" : " · démon réseau arrêté (baux enregistrés)")
                    )
                    .font(.callout)
                    Text("Les VM se résolvent par « nom-de-la-vm.ferrovisor ».").font(.callout).foregroundStyle(.secondary)

                    HStack {
                        Text("Baux DHCP").font(.headline)
                        Spacer()
                        Button {
                            openWindow(id: "capture", value: CaptureWindowTarget(network: d.summary.name))
                        } label: { Label("Capturer ce réseau…", systemImage: "waveform.path.ecg") }
                    }
                    if d.leases.isEmpty {
                        Text("Aucun bail.").foregroundStyle(.secondary)
                    }
                    ForEach(d.leases, id: \.mac) { l in
                        HStack {
                            Text(l.ip).monospaced().lineLimit(1).frame(width: 110, alignment: .leading)
                            Text(NetworkLogic.leaseOwner(vm: l.vm, hostname: l.hostname)).lineLimit(1)
                                .frame(width: 130, alignment: .leading)
                            // Adresse MAC : chasse fixe, jamais coupée en deux lignes.
                            Text(l.mac).monospaced().foregroundStyle(.secondary)
                                .lineLimit(1).fixedSize(horizontal: true, vertical: false)
                            Spacer(minLength: 8)
                            Text(NetworkLogic.expiryText(expires: l.expires, now: UInt64(Date().timeIntervalSince1970)))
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
                    reserveForm

                    ForwardsSection(network: d.summary)

                    if !d.cards.isEmpty {
                        Text("Cartes connectées").font(.headline)
                        ForEach(d.cards, id: \.mac) { c in
                            HStack {
                                Text(
                                    "\(c.vm) (carte \(c.nic + 1)) · \(c.ip ?? "sans adresse") · reçu \(NetworkLogic.bytesText(c.rxBytes)), émis \(NetworkLogic.bytesText(c.txBytes))"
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

                    let block = NetworkLogic.deleteBlock(d.summary, usedBy: model.vmsUsing(network: d.summary.name))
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
                Text(NetworkLogic.kindTitle(.shared)).tag(NetworkKind.shared)
                Text(NetworkLogic.kindTitle(.internal)).tag(NetworkKind.internal)
                Text(NetworkLogic.kindTitle(.isolated)).tag(NetworkKind.isolated)
            }
            Text(NetworkLogic.kindExplanation(ui.newKind)).font(.callout).foregroundStyle(.secondary)
            if ui.newKind == .isolated {
                Toggle("Serveur DHCP", isOn: $ui.newDhcp)
            }
            TextField("Sous-réseau /24 (vide : automatique)", text: $ui.newSubnet)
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
