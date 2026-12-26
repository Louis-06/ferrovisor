import FerrovisorKit
import Foundation

extension AppModel {
    func loadSnapshots(_ name: String) async {
        do {
            let list = try await service.listSnapshots(name)
            // Relevé périodique : rien n'est redessiné si rien n'a changé.
            if snapshotUI.list[name] != list { snapshotUI.list[name] = list }
            if snapshotUI.listError[name] != nil { snapshotUI.listError[name] = nil }
        } catch {
            snapshotUI.listError[name] = message(for: error)
        }
    }

    /// Exécute une opération longue sur une VM avec progression ; les erreurs vont à `onError`
    /// (sinon à l'alerte générale).
    func runLong(
        _ name: String, _ label: String,
        _ work: (@escaping ProgressHandler) async throws -> Void,
        onError: ((Error) -> Bool)? = nil
    ) async {
        pending[name] = label
        progress[name] = nil
        criticalOperations += 1
        defer {
            pending[name] = nil
            progress[name] = nil
            criticalOperations -= 1
        }
        let handler: ProgressHandler = { [weak self] phase, fraction in
            Task { @MainActor in
                guard let self, self.pending[name] != nil else { return }
                self.pending[name] = phase
                self.progress[name] = fraction
            }
        }
        do {
            try await work(handler)
        } catch {
            if onError?(error) != true { errorMessage = message(for: error) }
        }
        await loadSnapshots(name)
        await refresh()
    }

    /// Prend un instantané : à froid (VM arrêtée) ou avec la mémoire (VM en marche).
    func takeSnapshot(_ name: String, snapshotName: String, description: String) async {
        let live = vms.first { $0.name == name }?.state == .running
        await runLong(
            name, live ? String(localized: "Instantané avec la mémoire…") : String(localized: "Instantané…"),
            { progress in
                _ = try await service.takeSnapshot(
                    name, snapshotName: snapshotName, description: description, progress: progress)
            },
            onError: { [snapshotUI] error in
                guard case FvError.LiveSnapshotUnsupported(let reason) = error else { return false }
                snapshotUI.shutdownOffer = ShutdownOffer(
                    vm: name, snapshotName: snapshotName, description: description, reason: reason)
                return true
            })
    }

    /// Repli sans arrêt : le disque seul, VM figée quelques secondes.
    func takeSnapshotDiskOnly(_ offer: ShutdownOffer) async {
        await runLong(offer.vm, String(localized: "Instantané…")) { progress in
            _ = try await service.takeSnapshotDiskOnly(
                offer.vm, snapshotName: offer.snapshotName, description: offer.description,
                progress: progress)
        }
    }

    /// Repli : arrête la VM proprement, instantané à froid, puis redémarre la VM.
    func takeSnapshotAfterShutdown(_ offer: ShutdownOffer) async {
        await runLong(offer.vm, String(localized: "Arrêt de la VM…")) { progress in
            _ = try await service.takeSnapshotAfterShutdown(
                offer.vm, snapshotName: offer.snapshotName, description: offer.description, restart: true,
                progress: progress)
        }
    }

    /// `diskOnly` : restaure uniquement le disque d'un instantané avec mémoire (accord explicite).
    func restoreSnapshot(_ target: SnapshotTarget, diskOnly: Bool = false) async {
        let name = target.vm
        snapshotUI.notice[name] = nil
        snapshotUI.unstable.remove(name)
        await runLong(
            name, String(localized: "Restauration de « \(target.snapshot.name) »…"),
            { progress in
                let r = try await service.restoreSnapshot(
                    name, snapshot: target.snapshot.id, resumeMemory: !diskOnly, progress: progress)
                snapshotUI.notice[name] = r.warning
            },
            onError: { [snapshotUI, self] error in
                if case FvError.MemoryNotRestorable(let reason) = error {
                    snapshotUI.diskOnlyOffer = DiskOnlyOffer(target: target, reason: reason)
                    return true
                }
                if case FvError.VmUnstable = error { snapshotUI.unstable.insert(name) }
                errorMessage = message(for: error)
                return true
            })
    }

    func deleteSnapshot(_ target: SnapshotTarget) async {
        criticalOperations += 1
        defer { criticalOperations -= 1 }
        await run(target.vm, String(localized: "Suppression de « \(target.snapshot.name) »…")) {
            try await service.deleteSnapshot(target.vm, snapshot: target.snapshot.id)
        }
        await loadSnapshots(target.vm)
    }

    func setAutoSnapshots(_ name: String, hours: UInt32, keep: UInt32) async {
        do {
            try await service.setAutoSnapshots(name, hours: hours, keep: keep)
        } catch {
            errorMessage = message(for: error)
        }
        await refresh()
    }

    /// VM en marche : au démarrage, le moteur s'en charge. Un échec (place, VM occupée) se retente au tour suivant.
    func takeAutoSnapshots() async {
        for vm in vms where vm.autoSnapshotHours > 0 && vm.state == .running && pending[vm.name] == nil {
            _ = try? await service.autoSnapshot(vm.name)
        }
    }

    func setTemplate(_ name: String, _ on: Bool) async {
        do {
            try await service.setTemplate(name, on)
        } catch {
            errorMessage = message(for: error)
        }
        await refresh()
    }

    /// Clone la VM de `cloneUI.source` ; la feuille reste ouverte (avec l'erreur) en cas d'échec.
    func cloneVM() async {
        guard let source = cloneUI.source else { return }
        let ui = cloneUI
        ui.working = true
        ui.error = nil
        do {
            let info = try await service.cloneVM(
                source, newName: ui.newName.trimmingCharacters(in: .whitespaces),
                settings: CloneSettings(
                    keepSnapshots: ui.keepSnapshots, freshTpm: ui.freshTPM,
                    snapshot: ui.snapshot, template: ui.template),
                progress: { _, _ in })
            ui.source = nil
            await refresh()
            selection = info.name
        } catch {
            ui.error = message(for: error)
        }
        ui.working = false
    }
}
