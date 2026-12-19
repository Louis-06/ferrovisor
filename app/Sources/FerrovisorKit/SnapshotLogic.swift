import Foundation

/// Textes et règles (purs, testables) de la fenêtre « Instantanés » et du clonage.
public enum SnapshotLogic {
    /// « 102 Mio », « 1,5 Gio » ; « — » pour 0 (instantané à froid, pas de mémoire).
    public static func sizeText(bytes: UInt64) -> String {
        if bytes == 0 { return "—" }
        let mib = Double(bytes) / 1_048_576
        if mib < 1024 { return "\(Int(mib.rounded())) Mio" }
        return String(format: "%.1f Gio", mib / 1024).replacingOccurrences(of: ".", with: ",")
    }

    /// Nature de l'instantané, pour la liste.
    public static func kindText(isLive: Bool, vmStateBytes: UInt64) -> String {
        guard isLive else { return "À froid" }
        let size = sizeText(bytes: vmStateBytes)
        return size == "—" ? "Avec mémoire" : "Avec mémoire (\(size))"
    }

    /// Ce que fera « Prendre un instantané » selon l'état de la VM ; `nil` : impossible.
    public static func takeDescription(running: Bool, stopped: Bool) -> String? {
        if running { return "VM en marche : l'instantané inclura la mémoire (retour sans redémarrer le système)." }
        if stopped { return "VM arrêtée : instantané à froid (disque, UEFI et TPM)." }
        return nil
    }

    /// Raison pour laquelle on ne peut pas revenir à cet instantané maintenant ; `nil` : possible.
    public static func restoreBlock(running: Bool, stopped: Bool, isLive: Bool, diskPresent: Bool) -> String? {
        if !diskPresent { return "L'instantané n'existe plus dans le disque : supprimez-le de la liste." }
        if running && !isLive { return "Instantané à froid : arrêtez la VM d'abord." }
        if !running && !stopped { return "La VM est en cours de démarrage ou d'arrêt." }
        return nil
    }

    /// Texte de confirmation avant de revenir à un instantané.
    public static func restoreConfirmation(running: Bool, isLive: Bool) -> String {
        var text = "L'état actuel non sauvegardé de la VM sera perdu."
        if isLive && !running {
            text += " La VM démarrera dans l'état exact de l'instantané (mémoire rechargée)."
        } else if isLive {
            text += " La VM sera arrêtée puis relancée dans l'état de l'instantané : le système reprendra là où il en était, sans redémarrer."
        }
        return text
    }

    /// Confirmation de la restauration « disque seul » d'un instantané avec mémoire : jamais
    /// proposée sans que l'utilisateur l'accepte explicitement.
    public static let diskOnlyConfirmation =
        "Seul le disque sera restauré : le système redémarrera comme après une coupure de courant (la mémoire de l'instantané ne sera pas rechargée) et peut signaler un arrêt incorrect."

    /// Texte de confirmation avant de supprimer un instantané.
    public static let deleteConfirmation =
        "L'instantané sera supprimé. qcow2 ne rend pas toujours la place tout de suite : elle est réutilisée par le disque."

    /// Avertissement du clonage quand le TPM est réinitialisé.
    public static let freshTpmWarning =
        "Si Windows a activé le chiffrement de l'appareil (BitLocker), un TPM neuf lui fera demander la clé de récupération au premier démarrage."

    public static let cloneDuplicateNote =
        "Windows sera en double (même nom de machine et même SID) : sans conséquence pour un usage personnel, à éviter sur un même domaine."

    /// Clone d'une VM Linux (étape 16h) : identité renouvelée par l'agent invité.
    public static let cloneLinuxNote =
        "Au premier démarrage, le clone prend son propre nom d'hôte (dérivé de son nom), un nouvel identifiant machine et de nouvelles clés SSH ; sa carte réseau reçoit une nouvelle adresse MAC. Le compte et son mot de passe ne changent pas. L'agent invité doit être installé et à jour."

    /// Refus d'un instantané avec la mémoire : titre du bouton de repli selon le système.
    public static func shutdownOfferButton(linux: Bool) -> String {
        linux ? "Arrêter la VM et prendre l'instantané" : "Arrêter Windows et prendre l'instantané"
    }

    /// Texte du repli : arrêt propre, instantané à froid, redémarrage.
    public static func shutdownOfferExplanation(linux: Bool) -> String {
        "\(linux ? "Linux" : "Windows") sera arrêté proprement, l'instantané pris à froid, puis la VM redémarrée."
    }

    /// Un nom de VM valide : 1 à 64 caractères parmi A-Z a-z 0-9 espace _ -.
    public static func isValidVMName(_ name: String) -> Bool {
        guard !name.isEmpty, name.count <= 64 else { return false }
        return name.unicodeScalars.allSatisfy {
            ($0.value < 128 && (CharacterSet.alphanumerics.contains($0))) || $0 == " " || $0 == "_" || $0 == "-"
        }
    }

    /// Nom proposé pour le clone : « <nom> copie », puis « <nom> copie 2 »…
    public static func suggestCloneName(from name: String, existing: [String]) -> String {
        var candidate = "\(name) copie"
        var n = 2
        while existing.contains(candidate) {
            candidate = "\(name) copie \(n)"
            n += 1
        }
        return String(candidate.prefix(64))
    }
}
