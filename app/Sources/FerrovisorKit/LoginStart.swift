import Darwin
import Foundation

/// Démarrage des VM à l'ouverture de session du Mac.
public enum LoginStart {
    /// Au-delà, ouvrir l'app est un geste de l'utilisateur, pas la suite de l'ouverture de session.
    static let window: TimeInterval = 180

    /// `asLoginItem` : macOS dit avoir lancé l'app à l'ouverture de session. Une seule fois par
    /// session (`handled` : ouverture déjà traitée), même si l'app est quittée puis rouverte.
    public static func shouldStart(asLoginItem: Bool, login: Date?, handled: Date?, now: Date) -> Bool {
        if let login, let handled, abs(login.timeIntervalSince(handled)) < 1 { return false }
        if asLoginItem { return true }
        guard let login else { return false }
        let age = now.timeIntervalSince(login)
        return age >= 0 && age < window
    }

    /// VM à démarrer : demandées, arrêtées et capables de démarrer.
    public static func targets(_ vms: [VmInfo]) -> [String] {
        vms.filter { $0.startAtLogin && $0.state == .stopped && $0.engineNative }.map(\.name)
    }

    /// Ouverture de la session graphique de l'utilisateur courant.
    public static func consoleLogin() -> Date? {
        setutxent()
        defer { endutxent() }
        let me = NSUserName()
        while let entry = getutxent()?.pointee {
            guard entry.ut_type == USER_PROCESS else { continue }
            let user = string(entry.ut_user)
            let line = string(entry.ut_line)
            if user == me, line == "console" {
                return Date(timeIntervalSince1970: TimeInterval(entry.ut_tv.tv_sec))
            }
        }
        return nil
    }

    private static func string<T>(_ tuple: T) -> String {
        withUnsafeBytes(of: tuple) { String(decoding: $0.prefix { $0 != 0 }, as: UTF8.self) }
    }
}
