import Foundation
import UniformTypeIdentifiers

// Fichiers de Windows vers le Mac (phase 4b). Les règles (seuils, textes, progression, glisser,
// synchronisation du presse-papiers) sont en Rust (`fv_core::logic::file_transfer`, étape 19h
// lot 3). Reste ici ce qui dépend de Foundation : l'attente d'un export (`ExportJob`) et son
// registre, et le type de fichier (UTType).

public enum FileTransferFlow {
    /// Type (UTI) d'un élément d'après son nom : dossier, extension connue, sinon donnée brute.
    public static func fileType(name: String, isDir: Bool) -> String {
        if isDir { return UTType.folder.identifier }
        let ext = (name as NSString).pathExtension
        if !ext.isEmpty, let t = UTType(filenameExtension: ext) { return t.identifier }
        return UTType.data.identifier
    }
}

/// Résultat d'un export de fichiers de Windows (côté Swift).
public struct ExportOutcome: Equatable, Sendable {
    public let ok: Bool
    public let message: String
    /// Noms des éléments dans la boîte d'envoi, dans l'ordre annoncé.
    public let items: [String]

    public init(ok: Bool, message: String, items: [String]) {
        self.ok = ok
        self.message = message
        self.items = items
    }

    public static func failure(_ message: String) -> ExportOutcome {
        ExportOutcome(ok: false, message: message, items: [])
    }
}

/// Un export en cours : attendu par le fournisseur de données du presse-papiers ou par une
/// promesse de fichier (fils quelconques), alimenté par les rappels de l'agent.
public final class ExportJob: @unchecked Sendable {
    public let id: String
    private let cond = NSCondition()
    private var result: ExportOutcome?
    private var done: UInt64 = 0
    private var total: UInt64 = 0
    private var progressHandler: (@Sendable (UInt64, UInt64) -> Void)?

    public init(id: String) {
        self.id = id
    }

    /// Fermeture appelée à chaque progression (fil quelconque).
    public func setProgressHandler(_ handler: (@Sendable (UInt64, UInt64) -> Void)?) {
        cond.lock()
        progressHandler = handler
        let (d, t) = (done, total)
        cond.unlock()
        if t > 0 { handler?(d, t) }
    }

    public var progress: (done: UInt64, total: UInt64) {
        cond.lock()
        defer { cond.unlock() }
        return (done, total)
    }

    public var outcome: ExportOutcome? {
        cond.lock()
        defer { cond.unlock() }
        return result
    }

    public func update(done: UInt64, total: UInt64) {
        cond.lock()
        guard result == nil else {
            cond.unlock()
            return
        }
        self.done = done
        self.total = total
        let handler = progressHandler
        cond.unlock()
        handler?(done, total)
    }

    public func complete(_ outcome: ExportOutcome) {
        cond.lock()
        if result == nil { result = outcome }
        cond.broadcast()
        cond.unlock()
    }

    /// Attend la fin (au plus `timeout` s). Sur le fil principal (`pumpRunLoop`), la boucle
    /// d'événements continue de tourner pendant l'attente : l'interface (progression, bouton
    /// Annuler) reste vivante alors que l'appelant, lui, est bloqué.
    public func wait(timeout: TimeInterval, pumpRunLoop: Bool) -> ExportOutcome? {
        let deadline = Date(timeIntervalSinceNow: timeout)
        if pumpRunLoop {
            while outcome == nil, Date() < deadline {
                RunLoop.current.run(mode: .default, before: Date(timeIntervalSinceNow: 0.05))
            }
            return outcome
        }
        cond.lock()
        defer { cond.unlock() }
        while result == nil {
            if !cond.wait(until: deadline) { break }
        }
        return result
    }
}

/// Exports en cours par identifiant. Les événements de l'agent peuvent arriver avant que l'appelant
/// ait enregistré son `ExportJob` (l'identifiant n'est connu qu'au retour de la demande) : ils
/// sont alors gardés et rejoués à l'enregistrement.
public final class ExportRegistry: @unchecked Sendable {
    private let lock = NSLock()
    private var jobs: [String: ExportJob] = [:]
    private var earlyProgress: [String: (UInt64, UInt64)] = [:]
    private var earlyResult: [String: ExportOutcome] = [:]

    public init() {}

    public func register(_ job: ExportJob) {
        lock.lock()
        jobs[job.id] = job
        let progress = earlyProgress.removeValue(forKey: job.id)
        let result = earlyResult.removeValue(forKey: job.id)
        lock.unlock()
        if let (d, t) = progress { job.update(done: d, total: t) }
        if let result { job.complete(result) }
    }

    public func progress(id: String, done: UInt64, total: UInt64) {
        lock.lock()
        let job = jobs[id]
        if job == nil { earlyProgress[id] = (done, total) }
        lock.unlock()
        job?.update(done: done, total: total)
    }

    public func complete(id: String, _ outcome: ExportOutcome) {
        lock.lock()
        let job = jobs[id]
        if job == nil { earlyResult[id] = outcome }
        lock.unlock()
        job?.complete(outcome)
    }

    public func remove(id: String) {
        lock.lock()
        jobs.removeValue(forKey: id)
        earlyProgress.removeValue(forKey: id)
        earlyResult.removeValue(forKey: id)
        lock.unlock()
    }

    /// Termine tous les exports en cours (déconnexion de l'agent, arrêt de la VM).
    public func failAll(_ message: String) {
        lock.lock()
        let all = Array(jobs.values)
        lock.unlock()
        for j in all { j.complete(.failure(message)) }
    }
}
