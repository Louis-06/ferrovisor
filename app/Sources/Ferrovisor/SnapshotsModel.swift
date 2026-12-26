import FerrovisorKit
import Foundation
import Observation

/// Un instantané visé par une confirmation (restauration ou suppression).
struct SnapshotTarget: Identifiable, Equatable {
    let vm: String
    let snapshot: SnapshotInfo
    var id: String { "\(vm)/\(snapshot.id)" }
}

/// Repli proposé quand l'instantané à chaud est impossible.
struct ShutdownOffer: Identifiable, Equatable {
    let vm: String
    let snapshotName: String
    let description: String
    let reason: String
    var id: String { vm }
}

/// Proposition (jamais appliquée d'office) de restaurer le disque seul quand la mémoire d'un
/// instantané ne peut pas être rechargée.
struct DiskOnlyOffer: Identifiable, Equatable {
    let target: SnapshotTarget
    let reason: String
    var id: String { target.id }
}

/// État de la fenêtre « Instantanés » (thread principal). Porté par le modèle : pas de @State
/// (le plugin de macros SwiftUI est absent des Command Line Tools).
@MainActor @Observable
final class SnapshotUI {
    var list: [String: [SnapshotInfo]] = [:]
    var listError: [String: String] = [:]
    /// VM pour laquelle la feuille « Prendre un instantané » est ouverte.
    var takeFor: String?
    var takeName = ""
    var takeDescription = ""
    var restoreTarget: SnapshotTarget?
    var deleteTarget: SnapshotTarget?
    var shutdownOffer: ShutdownOffer?
    var diskOnlyOffer: DiskOnlyOffer?
    /// Réserve affichée après une restauration réussie (mémoire non rechargée, etc.), par VM.
    var notice: [String: String] = [:]
    /// La VM est dans un état incohérent après une restauration à chaud ratée : arrêt forcé.
    var unstable: Set<String> = []

    func startTake(_ vm: String) {
        takeName = ""
        takeDescription = ""
        takeFor = vm
    }
}

/// État de la feuille « Cloner… ».
@MainActor @Observable
final class CloneUI {
    var source: String?
    var newName = ""
    var keepSnapshots = false
    /// Réinitialiser le TPM (décoché par défaut : le TPM est copié, clone identique).
    var freshTPM = false
    /// Instantané copié à la place de l'état actuel (identifiant).
    var snapshot: String?
    /// Le clone est lui-même un modèle.
    var template = false
    var working = false
    var error: String?

    func start(source: String, existing: [String]) {
        self.source = source
        newName = snapshotSuggestCloneName(name: source, existing: existing)
        keepSnapshots = false
        freshTPM = false
        snapshot = nil
        template = false
        working = false
        error = nil
    }
}
