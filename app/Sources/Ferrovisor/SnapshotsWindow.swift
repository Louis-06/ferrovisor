import FerrovisorKit
import SwiftUI

/// Fenêtre « Instantanés » d'une VM : liste chronologique, prise, retour et suppression.
struct SnapshotsWindow: View {
    @Environment(AppModel.self) private var model
    @State private var visibility = VisibilityGate()
    let name: String

    private var vm: VmInfo? { model.vms.first { $0.name == name } }
    private var isLinux: Bool { vm?.isLinux ?? false }
    private var running: Bool { vm?.state == .running }
    private var stopped: Bool { vm?.state == .stopped }
    private var busy: String? { model.pending[name] }

    var body: some View {
        @Bindable var ui = model.snapshotUI
        return VStack(alignment: .leading, spacing: 12) {
            header
            if let busy {
                HStack(spacing: 10) {
                    if let f = model.progress[name] {
                        ProgressView(value: f).frame(width: 160)
                    } else {
                        ProgressView().controlSize(.small)
                    }
                    Text(busy)
                }
                .padding(10)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(.quaternary, in: RoundedRectangle(cornerRadius: 8))
            }
            if ui.unstable.contains(name) {
                HStack {
                    Label(
                        "La restauration de la mémoire a échoué : la VM est dans un état incohérent.",
                        systemImage: "exclamationmark.octagon.fill"
                    )
                    .foregroundStyle(.red)
                    Spacer()
                    Button("Forcer l'arrêt") {
                        ui.unstable.remove(name)
                        Task { await model.stop(name, force: true) }
                    }
                }
            }
            if let notice = ui.notice[name] {
                Label(notice, systemImage: "info.circle").foregroundStyle(.orange)
            }
            if let err = ui.listError[name] {
                Label(err, systemImage: "exclamationmark.triangle").foregroundStyle(.red)
            }
            list
            automatic
        }
        .padding(20)
        .frame(minWidth: 620, minHeight: 380)
        .sheet(
            isPresented: Binding(
                get: { ui.takeFor == name }, set: { if !$0 && ui.takeFor == name { ui.takeFor = nil } })
        ) {
            TakeSnapshotSheet(name: name)
        }
        .confirmationDialog(
            "Revenir à cet instantané ?",
            isPresented: Binding(
                get: { ui.restoreTarget?.vm == name }, set: { if !$0 { ui.restoreTarget = nil } }),
            titleVisibility: .visible, presenting: ui.restoreTarget
        ) { target in
            Button("Revenir à « \(target.snapshot.name) »", role: .destructive) {
                Task { await model.restoreSnapshot(target) }
            }
        } message: { target in
            Text(snapshotRestoreConfirmation(running: running, isLive: target.snapshot.isLive))
        }
        .confirmationDialog(
            "La mémoire de l'instantané ne peut pas être rechargée",
            isPresented: Binding(
                get: { ui.diskOnlyOffer?.target.vm == name }, set: { if !$0 { ui.diskOnlyOffer = nil } }),
            titleVisibility: .visible, presenting: ui.diskOnlyOffer
        ) { offer in
            // Le disque seul exige une VM arrêtée ; aucun bouton par défaut : choix explicite.
            if !running {
                Button("Restaurer le disque seul (le système redémarrera)", role: .destructive) {
                    Task { await model.restoreSnapshot(offer.target, diskOnly: true) }
                }
            }
            Button("Annuler", role: .cancel) {}
        } message: { offer in
            Text("\(offer.reason)\n\(running ? String(localized: "Arrêtez la VM pour pouvoir restaurer le disque seul.") : snapshotDiskOnlyConfirmation())")
        }
        .confirmationDialog(
            "Supprimer cet instantané ?",
            isPresented: Binding(
                get: { ui.deleteTarget?.vm == name }, set: { if !$0 { ui.deleteTarget = nil } }),
            titleVisibility: .visible, presenting: ui.deleteTarget
        ) { target in
            Button("Supprimer « \(target.snapshot.name) »", role: .destructive) {
                Task { await model.deleteSnapshot(target) }
            }
        } message: { _ in
            Text(snapshotDeleteConfirmation())
        }
        .confirmationDialog(
            "Instantané avec la mémoire impossible",
            isPresented: Binding(
                get: { ui.shutdownOffer?.vm == name }, set: { if !$0 { ui.shutdownOffer = nil } }),
            titleVisibility: .visible, presenting: ui.shutdownOffer
        ) { offer in
            Button("Disque seul, sans arrêter la VM") {
                Task { await model.takeSnapshotDiskOnly(offer) }
            }
            Button(snapshotShutdownOfferButton(linux: isLinux)) {
                Task { await model.takeSnapshotAfterShutdown(offer) }
            }
        } message: { offer in
            Text("\(offer.reason)\n\(snapshotRunningDiskExplanation())\n\(snapshotShutdownOfferExplanation(linux: isLinux))")
        }
        .windowVisibility(visibility)
        .task {
            while !Task.isCancelled {
                await visibility.waitUntilVisible()
                if Task.isCancelled { return }
                await model.loadSnapshots(name)
                try? await Task.sleep(for: .seconds(2))
            }
        }
        .navigationTitle("Instantanés — \(name)")
    }

    private var header: some View {
        HStack(alignment: .top) {
            VStack(alignment: .leading, spacing: 4) {
                Text("Instantanés de « \(name) »").font(.title2.bold())
                Text(snapshotTakeDescription(running: running, stopped: stopped)
                    ?? String(localized: "La VM est en cours de démarrage ou d'arrêt."))
                    .font(.caption).foregroundStyle(.secondary)
            }
            Spacer()
            Button {
                model.snapshotUI.startTake(name)
            } label: {
                Label("Prendre un instantané…", systemImage: "camera")
            }
            .buttonStyle(.borderedProminent)
            .disabled(busy != nil || !(running || stopped))
        }
    }

    /// Réglage des instantanés automatiques.
    @ViewBuilder private var automatic: some View {
        if let vm = model.vms.first(where: { $0.name == name }), !vm.template {
            let hours = Binding(
                get: { vm.autoSnapshotHours },
                set: { h in
                    Task { await model.setAutoSnapshots(name, hours: h, keep: vm.autoSnapshotKeep) }
                })
            let keep = Binding(
                get: { vm.autoSnapshotKeep },
                set: { k in
                    Task { await model.setAutoSnapshots(name, hours: vm.autoSnapshotHours, keep: k) }
                })
            HStack(spacing: 16) {
                Picker("Instantanés automatiques", selection: hours) {
                    Text("Jamais").tag(UInt32(0))
                    Text("Toutes les heures").tag(UInt32(1))
                    Text("Chaque jour").tag(UInt32(24))
                    Text("Chaque semaine").tag(UInt32(168))
                }
                .fixedSize()
                if vm.autoSnapshotHours > 0 {
                    Stepper("Garder les \(Int(vm.autoSnapshotKeep)) derniers", value: keep, in: 1...30)
                        .fixedSize()
                }
                Spacer()
            }
            .help(
                "Pris avant un démarrage, ou pendant la marche si Ferrovisor est ouvert. Vos propres instantanés ne sont jamais effacés.")
        }
    }

    @ViewBuilder
    private var list: some View {
        let items = Array((model.snapshotUI.list[name] ?? []).reversed())
        if items.isEmpty {
            ContentUnavailableView(
                "Aucun instantané", systemImage: "camera",
                description: Text("Prenez un instantané pour pouvoir revenir à l'état actuel de la VM."))
        } else {
            List(items, id: \.id) { snap in
                row(snap)
            }
        }
    }

    private func row(_ snap: SnapshotInfo) -> some View {
        let block = snapshotRestoreBlock(
            running: running, stopped: stopped, isLive: snap.isLive, diskPresent: snap.diskPresent)
        return HStack(alignment: .top, spacing: 12) {
            Image(systemName: snap.isLive ? "memorychip" : "snowflake")
                .foregroundStyle(snap.isLive ? Color.rust : .secondary)
                .frame(width: 22)
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 6) {
                    Text(snap.name).fontWeight(.semibold)
                    if snap.auto {
                        Text("Automatique").font(.caption2)
                            .padding(.horizontal, 6).padding(.vertical, 1)
                            .background(.quaternary, in: Capsule())
                    }
                    if snap.current {
                        Text("État courant").font(.caption2)
                            .padding(.horizontal, 6).padding(.vertical, 1)
                            .background(Color.rust.opacity(0.2), in: Capsule())
                    }
                }
                if !snap.description.isEmpty {
                    Text(snap.description).foregroundStyle(.secondary).lineLimit(2)
                }
                Text(
                    "\(Date(timeIntervalSince1970: TimeInterval(snap.createdAt)).formatted(date: .abbreviated, time: .shortened)) · \(snapshotKindText(isLive: snap.isLive, whileRunning: snap.whileRunning, vmStateBytes: snap.vmStateBytes))"
                )
                .font(.caption).foregroundStyle(.secondary)
                if !snap.diskPresent {
                    Label("Instantané du disque manquant", systemImage: "exclamationmark.triangle")
                        .font(.caption).foregroundStyle(.red)
                }
            }
            Spacer()
            Button("Revenir…") {
                model.snapshotUI.restoreTarget = SnapshotTarget(vm: name, snapshot: snap)
            }
            .help(block ?? String(localized: "Revenir à cet état"))
            .disabled(busy != nil || block != nil)
            Button("Supprimer…", role: .destructive) {
                model.snapshotUI.deleteTarget = SnapshotTarget(vm: name, snapshot: snap)
            }
            .disabled(busy != nil || !(running || stopped))
        }
        .padding(.vertical, 4)
    }
}

/// Feuille « Prendre un instantané » : nom et description.
struct TakeSnapshotSheet: View {
    @Environment(AppModel.self) private var model
    let name: String

    var body: some View {
        @Bindable var ui = model.snapshotUI
        let vm = model.vms.first { $0.name == name }
        return VStack(alignment: .leading, spacing: 14) {
            Text("Prendre un instantané").font(.title2.bold())
            Text(
                snapshotTakeDescription(running: vm?.state == .running, stopped: vm?.state == .stopped)
                    ?? String(localized: "La VM est en cours de démarrage ou d'arrêt.")
            )
            .foregroundStyle(.secondary)
            Form {
                TextField("Nom", text: $ui.takeName)
                TextField("Description (facultatif)", text: $ui.takeDescription, axis: .vertical)
                    .lineLimit(2...4)
            }
            .formStyle(.grouped)
            HStack {
                Spacer()
                Button("Annuler", role: .cancel) { ui.takeFor = nil }
                    .keyboardShortcut(.cancelAction)
                Button("Prendre l'instantané") {
                    let (n, d) = (ui.takeName, ui.takeDescription)
                    ui.takeFor = nil
                    Task { await model.takeSnapshot(name, snapshotName: n, description: d) }
                }
                .keyboardShortcut(.defaultAction)
                .buttonStyle(.borderedProminent)
                .disabled(ui.takeName.trimmingCharacters(in: .whitespaces).isEmpty)
            }
        }
        .padding(20)
        .frame(width: 440)
    }
}
