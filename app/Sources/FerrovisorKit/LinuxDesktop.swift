import Foundation

/// Bureau graphique d'une VM Linux (étape 16d) : choix à la création et état de l'assistant de
/// session dans la fiche de la VM. Logique pure, testée dans `LinuxDesktopTests`.
public enum LinuxDesktopLogic {
    /// Disque minimal avec un bureau (le bureau seul occupe 4 à 7 Gio, mises à jour comprises).
    public static let minDiskGib: UInt64 = 20
    /// Mémoire minimale avec un bureau ; 4 Gio conseillés.
    public static let minMemoryMib: UInt64 = 2048
    public static let recommendedMemoryMib: UInt64 = 4096

    /// Bureau installé par défaut pour une distribution : GNOME (Ubuntu, Debian, Fedora), Xfce
    /// (Kali) ; `nil` : aucun bureau proposé (Alpine, autre).
    public static func defaultDesktopName(distro: String) -> String? {
        switch distro {
        case "ubuntu", "debian", "fedora": "GNOME"
        case "kali": "Xfce"
        default: nil
        }
    }

    /// Le bureau s'installe depuis une image cloud (cloud-init) ou par l'installation automatique
    /// d'une ISO (agent, première configuration) ; pas avec l'installateur assisté.
    public static func isOffered(
        source: LinuxCreation.Source, distro: String, unattended: Bool = false
    ) -> Bool {
        (source != .iso || unattended) && defaultDesktopName(distro: distro) != nil
    }

    /// Valeur de `LinuxCreateRequest.desktop` : `default` (bureau de la distribution) ou `none`.
    public static func requestValue(
        wanted: Bool, source: LinuxCreation.Source, distro: String, unattended: Bool = false
    ) -> String {
        wanted && isOffered(source: source, distro: distro, unattended: unattended)
            ? "default" : "none"
    }

    /// Ce qui empêche de créer la VM avec un bureau (`nil` : rien).
    public static func problem(distro: String, diskGib: UInt64, memoryMib: UInt64) -> String? {
        let name = defaultDesktopName(distro: distro) ?? "Le bureau"
        if diskGib < minDiskGib {
            return "\(name) demande un disque d'au moins \(minDiskGib) Gio."
        }
        if memoryMib < minMemoryMib {
            return "\(name) demande au moins \(minMemoryMib / 1024) Gio de mémoire (4 Gio conseillés)."
        }
        return nil
    }

    /// Conseil affiché sous le réglage du bureau (taille, durée, réseau).
    public static func hint(distro: String, memoryMib: UInt64) -> String {
        let name = defaultDesktopName(distro: distro) ?? "Le bureau"
        var text =
            "\(name) est installé au premier démarrage depuis les dépôts officiels de la distribution : "
            + "environ 0,7 à 2 Go à télécharger, 4 à 10 minutes selon la connexion. La VM s'ouvre sur le "
            + "bureau avec le clavier français et la session ouverte automatiquement."
        if memoryMib < recommendedMemoryMib {
            text += " 4 Gio de mémoire sont conseillés."
        }
        return text
    }

    // MARK: - Fiche de la VM

    public enum Tone: Equatable, Sendable { case ok, info, warning }

    public struct Line: Equatable, Sendable {
        public let label: String
        public let text: String
        public let tone: Tone
    }

    /// L'installation du bureau est-elle en cours (ou en attente) ?
    public static func installInProgress(_ s: GuestSession?) -> Bool {
        guard let s else { return false }
        return s.installState == "pending" || s.installState == "installing"
    }

    /// Texte lisible de l'écran d'une session (`1600×900 à 200 %`).
    public static func screenText(_ s: GuestSession) -> String {
        guard s.width > 0, s.height > 0 else { return "inconnu" }
        var text = "\(s.width)×\(s.height)"
        if s.scalePercent > 0 { text += " à \(s.scalePercent) %" }
        return text
    }

    static func serverName(_ raw: String) -> String {
        switch raw {
        case "wayland": "Wayland"
        case "x11": "X11"
        case "": "serveur inconnu"
        default: raw
        }
    }

    static func clipboardRoute(_ raw: String) -> String {
        switch raw {
        case "gnome-extension": "extension GNOME Shell"
        case "x11": "X11"
        case "": "aucune"
        default: raw
        }
    }

    /// Lignes de la fiche : installation du bureau, assistant de session, presse-papiers, écran.
    /// `session` : dernier état annoncé par l'agent (`nil` : agent sans assistant) ;
    /// `clipboardSharing` : réglage « Partager le presse-papiers » de la VM.
    public static func lines(session: GuestSession?, clipboardSharing: Bool, desktopRequested: String?)
        -> [Line]
    {
        var out: [Line] = []
        guard let s = session else {
            return [Line(label: "Assistant de session", text: "non signalé par cet agent (mise à jour de l'agent nécessaire)", tone: .info)]
        }
        switch s.provision {
        case "running":
            out.append(Line(label: "Première configuration", text: s.provisionDetail.isEmpty ? "en cours" : s.provisionDetail, tone: .info))
        case "failed":
            out.append(
                Line(
                    label: "Première configuration",
                    text: "échec : \(s.provisionDetail) (le média cidata est conservé)", tone: .warning))
        case "done":
            let note = s.provisionDetail.isEmpty ? "" : " (\(s.provisionDetail))"
            out.append(Line(label: "Première configuration", text: "terminée\(note)", tone: .ok))
        default:
            break
        }
        switch s.installState {
        case "pending", "installing":
            let d = s.installDetail.isEmpty ? "en cours" : s.installDetail
            out.append(Line(label: "Installation du bureau", text: d, tone: .info))
        case "failed":
            let d = s.installDetail.isEmpty ? "raison inconnue" : s.installDetail
            out.append(
                Line(
                    label: "Installation du bureau",
                    text: "échec : \(d) (journal : /var/log/ferrovisor-desktop.log dans la VM)",
                    tone: .warning))
        case "done":
            out.append(Line(label: "Installation du bureau", text: "terminée", tone: .ok))
        default:
            break
        }
        if s.assistant {
            let who = s.user.isEmpty ? "" : "\(s.user), "
            let desk = s.desktop.isEmpty ? "" : "bureau \(s.desktop), "
            out.append(
                Line(
                    label: "Assistant de session", text: "actif (\(who)\(desk)\(serverName(s.server)))",
                    tone: .ok))
            if !clipboardSharing {
                out.append(Line(label: "Presse-papiers", text: "désactivé dans les réglages de la VM", tone: .info))
            } else if s.clipboardOk {
                out.append(
                    Line(label: "Presse-papiers", text: "partagé (\(clipboardRoute(s.clipboard)))", tone: .ok))
            } else {
                out.append(
                    Line(label: "Presse-papiers", text: "indisponible dans cette session", tone: .warning))
            }
            var caps: [String] = []
            caps.append(s.resize ? "suit la fenêtre" : "taille fixe")
            if s.scale { caps.append("échelle réglable") }
            out.append(
                Line(label: "Écran invité", text: "\(screenText(s)) (\(caps.joined(separator: ", ")))", tone: .info))
        } else if !installInProgress(s) {
            let waiting = desktopRequested != nil && s.installState == "done"
            out.append(
                Line(
                    label: "Assistant de session",
                    text: waiting
                        ? "en attente de l'ouverture de session (redémarrage ou connexion)"
                        : "aucune session graphique ouverte",
                    tone: .info))
        }
        if !s.note.isEmpty { out.append(Line(label: "Remarque", text: s.note, tone: .warning)) }
        return out
    }
}
