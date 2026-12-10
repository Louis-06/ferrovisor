import Foundation
import UniformTypeIdentifiers

// Fichiers de Windows vers le Mac (phase 4b) : logique pure, sans AppKit.

/// Ce que le presse-papiers du Mac contient de nouveau, à transmettre à Windows.
public enum LocalClipboard: Equatable, Sendable {
    case text(String)
    case files([URL])
}

/// Seuils et textes du copier-coller et du glisser de fichiers de Windows.
public enum FileTransferFlow {
    /// En dessous de cette taille totale, les fichiers du presse-papiers de Windows sont copiés
    /// en avance dès l'annonce (le collage est alors instantané) ; au-delà, à la demande.
    public static let precopyLimit: UInt64 = 256 * 1024 * 1024
    /// Au-delà de ce délai d'attente d'un export, abandon (le Finder n'attend pas indéfiniment).
    public static let exportTimeout: TimeInterval = 15 * 60
    /// Délai avant d'afficher la fenêtre de progression.
    public static let progressDelay: TimeInterval = 1.0

    public static func shouldPrecopy(totalSize: UInt64) -> Bool {
        totalSize < precopyLimit
    }

    /// Taille lisible : « 512 octets », « 1,5 Ko », « 40 Mo », « 2,3 Go » (unités décimales, comme
    /// le Finder).
    public static func sizeText(_ bytes: UInt64) -> String {
        if bytes < 1000 { return "\(bytes) octets" }
        let units = ["Ko", "Mo", "Go", "To"]
        var value = Double(bytes)
        var unit = ""
        for u in units {
            value /= 1000
            unit = u
            if value < 1000 { break }
        }
        let text = value < 10 ? String(format: "%.1f", value) : String(format: "%.0f", value)
        return "\(text.replacingOccurrences(of: ".", with: ",")) \(unit)"
    }

    /// « 12 Mo sur 40 Mo (30 %) » ; sans total connu, la quantité copiée seule.
    public static func progressText(done: UInt64, total: UInt64) -> String {
        guard total > 0 else { return sizeText(done) }
        let d = min(done, total)
        return "\(sizeText(d)) sur \(sizeText(total)) (\(Int(Double(d) / Double(total) * 100)) %)"
    }

    /// Fraction 0…1 de la progression (nil si le total est inconnu).
    public static func fraction(done: UInt64, total: UInt64) -> Double? {
        total > 0 ? min(1, Double(done) / Double(total)) : nil
    }

    /// Type (UTI) d'un élément d'après son nom : dossier, extension connue, sinon donnée brute.
    public static func fileType(name: String, isDir: Bool) -> String {
        if isDir { return UTType.folder.identifier }
        let ext = (name as NSString).pathExtension
        if !ext.isEmpty, let t = UTType(filenameExtension: ext) { return t.identifier }
        return UTType.data.identifier
    }

    /// Texte de l'alerte affichée quand un export de fichiers de Windows échoue (`message` : celui de
    /// l'agent). `nil` si l'utilisateur a lui-même annulé : rien à signaler.
    public static func failureAlert(message: String) -> (title: String, text: String)? {
        let reason = message.trimmingCharacters(in: .whitespacesAndNewlines)
        if reason == "annulé" { return nil }
        let detail = reason.isEmpty ? "L'agent de Windows n'a donné aucune explication." : reason
        return (
            "Impossible de copier les fichiers depuis Windows",
            "\(detail)\n\nLes fichiers n'ont pas été copiés sur le Mac. Si le Finder signale que "
                + "les éléments du presse-papiers ne peuvent pas être collés, c'est la conséquence de cet échec."
        )
    }

    /// Titre de la fenêtre de progression.
    public static func progressTitle(count: Int) -> String {
        count == 1 ? "Copie d'un élément depuis Windows…" : "Copie de \(count) éléments depuis Windows…"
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

/// Détection du glisser « hors de la vue » : l'utilisateur tient le bouton gauche enfoncé dans la
/// vue de Windows et sort le pointeur. Une seule sonde par sortie ; après un refus (pas de glisser
/// de fichiers dans Windows) une nouvelle sonde n'est possible qu'après être rentré dans la vue.
public struct DragOutState: Sendable, Equatable {
    public private(set) var pressed = false
    /// Séquence de la sonde en attente de réponse.
    public private(set) var probing: UInt64?
    private var probedThisExit = false

    public init() {}

    public enum Answer: Equatable, Sendable {
        /// Démarrer la session de glisser Mac (le bouton est toujours enfoncé).
        case beginSession
        /// Rien à faire (aucun fichier, bouton relâché entre-temps, réponse périmée).
        case ignore
    }

    public mutating func mouseDown() {
        pressed = true
        probedThisExit = false
    }

    /// Faut-il envoyer une sonde maintenant ? (`inside` : le pointeur est dans la vue.)
    public mutating func mouseDragged(inside: Bool) -> Bool {
        guard pressed else { return false }
        if inside {
            probedThisExit = false
            return false
        }
        guard !probedThisExit, probing == nil else { return false }
        probedThisExit = true
        return true
    }

    public mutating func probeSent(seq: UInt64) {
        probing = seq
    }

    /// Réponse de l'agent. Renvoie ce que la vue doit faire.
    public mutating func answered(seq: UInt64, hasFiles: Bool) -> Answer {
        guard probing == seq else { return .ignore }
        probing = nil
        return hasFiles && pressed ? .beginSession : .ignore
    }

    /// Bouton relâché. Renvoie la sonde à annuler (`drag_finish` non déposé), s'il y en a une.
    public mutating func mouseUp() -> UInt64? {
        pressed = false
        probedThisExit = false
        defer { probing = nil }
        return probing
    }

    /// La session de glisser Mac a pris le relais : la vue ne verra plus le relâchement.
    public mutating func sessionStarted() {
        pressed = false
        probing = nil
    }
}
