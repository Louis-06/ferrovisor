import Foundation

/// Bureau graphique d'une VM Linux (étape 16d) : choix à la création et état de l'assistant de
/// session dans la fiche de la VM. Logique pure, testée dans `LinuxDesktopTests`.
public enum LinuxDesktopLogic {
    /// Mémoire conseillée avec un bureau (le minimum, le disque minimal et le bureau par défaut de
    /// chaque distribution viennent du cœur : `fv_core::logic::linux_creation`, étape 19h).
    public static let recommendedMemoryMib: UInt64 = 4096

    /// Conseil affiché sous le réglage du bureau (taille, durée, réseau).
    public static func hint(distro: String, memoryMib: UInt64) -> String {
        let name = linuxDefaultDesktopName(distro: distro) ?? String(localized: "Le bureau")
        var text =
            String(localized: "\(name) est installé au premier démarrage depuis les dépôts officiels de la distribution : environ 0,7 à 2 Go à télécharger, 4 à 10 minutes selon la connexion. La VM s'ouvre sur le bureau avec le clavier du Mac et la session ouverte automatiquement.")
        if memoryMib < recommendedMemoryMib {
            text += String(localized: " 4 Gio de mémoire sont conseillés.")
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
        guard s.width > 0, s.height > 0 else { return String(localized: "inconnu") }
        var text = "\(s.width)×\(s.height)"
        if s.scalePercent > 0 { text += String(localized: " à \(Int(s.scalePercent)) %") }
        return text
    }

    static func serverName(_ raw: String) -> String {
        switch raw {
        case "wayland": "Wayland"
        case "x11": "X11"
        case "": String(localized: "serveur inconnu")
        default: raw
        }
    }

    static func clipboardRoute(_ raw: String) -> String {
        switch raw {
        case "gnome-extension": String(localized: "extension GNOME Shell")
        case "x11": "X11"
        case "": String(localized: "aucune")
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
            return [Line(label: String(localized: "Assistant de session"), text: String(localized: "non signalé par cet agent (mise à jour de l'agent nécessaire)"), tone: .info)]
        }
        switch s.provision {
        case "running":
            out.append(Line(label: String(localized: "Première configuration"), text: s.provisionDetail.isEmpty ? String(localized: "en cours") : s.provisionDetail, tone: .info))
        case "failed":
            out.append(
                Line(
                    label: String(localized: "Première configuration"),
                    text: String(localized: "échec : \(s.provisionDetail) (le média cidata est conservé)"), tone: .warning))
        case "done":
            let note = s.provisionDetail.isEmpty ? "" : " (\(s.provisionDetail))"
            out.append(Line(label: String(localized: "Première configuration"), text: String(localized: "terminée\(note)"), tone: .ok))
        default:
            break
        }
        switch s.installState {
        case "pending", "installing":
            let d = s.installDetail.isEmpty ? String(localized: "en cours") : s.installDetail
            out.append(Line(label: String(localized: "Installation du bureau"), text: d, tone: .info))
        case "failed":
            let d = s.installDetail.isEmpty ? String(localized: "raison inconnue") : s.installDetail
            out.append(
                Line(
                    label: String(localized: "Installation du bureau"),
                    text: String(localized: "échec : \(d) (journal : /var/log/ferrovisor-desktop.log dans la VM)"),
                    tone: .warning))
        case "done":
            out.append(Line(label: String(localized: "Installation du bureau"), text: String(localized: "terminée"), tone: .ok))
        default:
            break
        }
        if s.assistant {
            let who = s.user.isEmpty ? "" : "\(s.user), "
            let desk = s.desktop.isEmpty ? "" : String(localized: "bureau \(s.desktop), ")
            out.append(
                Line(
                    label: String(localized: "Assistant de session"), text: String(localized: "actif (\(who)\(desk)\(serverName(s.server)))"),
                    tone: .ok))
            if !clipboardSharing {
                out.append(Line(label: String(localized: "Presse-papiers"), text: String(localized: "désactivé dans les réglages de la VM"), tone: .info))
            } else if s.clipboardOk {
                out.append(
                    Line(label: String(localized: "Presse-papiers"), text: String(localized: "partagé (\(clipboardRoute(s.clipboard)))"), tone: .ok))
            } else {
                out.append(
                    Line(label: String(localized: "Presse-papiers"), text: String(localized: "indisponible dans cette session"), tone: .warning))
            }
            var caps: [String] = []
            caps.append(s.resize ? String(localized: "taille réglable") : String(localized: "taille fixe"))
            if s.scale { caps.append(String(localized: "échelle réglable")) }
            out.append(
                Line(label: String(localized: "Écran invité"), text: "\(screenText(s)) (\(caps.joined(separator: ", ")))", tone: .info))
        } else if !installInProgress(s) {
            let waiting = desktopRequested != nil && s.installState == "done"
            out.append(
                Line(
                    label: String(localized: "Assistant de session"),
                    text: waiting
                        ? String(localized: "en attente de l'ouverture de session (redémarrage ou connexion)")
                        : String(localized: "aucune session graphique ouverte"),
                    tone: .info))
        }
        if !s.note.isEmpty { out.append(Line(label: String(localized: "Remarque"), text: s.note, tone: .warning)) }
        return out
    }
}
