import Foundation

/// Création d'une VM Linux depuis l'assistant (étape 16a) : validation, valeurs par défaut et
/// construction de la requête. Logique pure, testée dans `LinuxCreationTests`.
public enum LinuxCreation {
    /// D'où vient le système de la VM.
    public enum Source: String, CaseIterable, Sendable {
        /// Image officielle du catalogue (Ubuntu, Debian, Fedora, Kali) : téléchargée et vérifiée
        /// par Ferrovisor, compte créé au premier démarrage (étape 16b).
        case catalog
        /// Image disque cloud préinstallée : compte créé au premier démarrage (rapide).
        case cloudImage
        /// Installateur d'une ISO (la distribution se pilote soi-même).
        case iso

        public var title: String {
            switch self {
            case .catalog: "Image officielle (téléchargée)"
            case .cloudImage: "Image disque cloud (fichier)"
            case .iso: "Image ISO (installateur)"
            }
        }
    }

    /// Distributions proposées, dans l'ordre d'affichage : (identifiant du cœur, nom).
    public static let distros: [(id: String, name: String)] = [
        ("ubuntu", "Ubuntu"), ("debian", "Debian"), ("fedora", "Fedora"),
        ("kali", "Kali Linux"), ("alpine", "Alpine"), ("other", "Autre"),
    ]

    /// Devine la distribution d'après le nom du fichier (`ubuntu-26.04-…img`, `kali-linux-…`).
    public static func guessDistro(fromFileName name: String) -> String {
        let n = name.lowercased()
        for (id, _) in distros where id != "other" && n.contains(id) { return id }
        return "other"
    }

    /// Nom d'utilisateur Linux valide : `[a-z_][a-z0-9_-]{0,31}`, pas `root`.
    public static func isValidUsername(_ u: String) -> Bool {
        guard !u.isEmpty, u.utf8.count <= 32, u != "root" else { return false }
        for (i, c) in u.unicodeScalars.enumerated() {
            let lower = c.value >= 97 && c.value <= 122
            let digit = c.value >= 48 && c.value <= 57
            if lower || c == "_" { continue }
            if i > 0 && (digit || c == "-") { continue }
            return false
        }
        return true
    }

    /// Propose un compte d'après le nom de session du Mac (minuscules, sans accents ni espaces).
    public static func suggestedUsername(from macUser: String) -> String {
        let folded = macUser.folding(options: [.diacriticInsensitive, .caseInsensitive], locale: nil)
            .lowercased()
        var out = ""
        for c in folded.unicodeScalars {
            if (c.value >= 97 && c.value <= 122) || c == "_" { out.unicodeScalars.append(c) }
            else if !out.isEmpty && ((c.value >= 48 && c.value <= 57) || c == "-") { out.unicodeScalars.append(c) }
        }
        let name = String(out.prefix(32))
        return isValidUsername(name) ? name : "linux"
    }

    /// Mot de passe acceptable : non vide, sans caractère de contrôle (saut de ligne compris).
    public static func isValidPassword(_ p: String) -> Bool {
        !p.isEmpty && !p.unicodeScalars.contains { $0.value < 32 || $0.value == 127 }
    }

    /// Ce qui empêche de créer la VM (`nil` : tout est prêt).
    public static func problem(
        source: Source, filePath: String?, username: String, password: String,
        catalogImage: CatalogImage? = nil, desktop: Bool = false, diskGib: UInt64 = 0,
        memoryMib: UInt64 = 0, unattended: Bool = false, distro: String? = nil
    ) -> String? {
        if desktop, let p = desktopProblem(
            source: source, distro: catalogImage?.distro ?? distro, diskGib: diskGib,
            memoryMib: memoryMib, unattended: unattended)
        {
            return p
        }
        switch source {
        case .catalog:
            guard let image = catalogImage else { return "Choisissez une image du catalogue." }
            if ImageCatalogLogic.needsRemoval(image) {
                return "Le fichier de « \(image.name) » dans le cache est inutilisable : supprimez-le puis retéléchargez-le."
            }
            if !isValidUsername(username) {
                return "Nom de compte invalide : minuscules, chiffres, « - » et « _ », sans « root »."
            }
            if let p = ImageCatalogLogic.accountProblem(user: username, image: image) { return p }
            if !isValidPassword(password) { return "Choisissez un mot de passe." }
            return nil
        case .iso:
            if filePath == nil { return "Choisissez une image ISO." }
            if unattended {
                if !isValidUsername(username) {
                    return "Nom de compte invalide : minuscules, chiffres, « - » et « _ », sans « root »."
                }
                if !isValidPassword(password) { return "Choisissez un mot de passe." }
            }
            return nil
        case .cloudImage:
            if filePath == nil { return "Choisissez une image disque cloud (.img, .qcow2)." }
            if !isValidUsername(username) {
                return "Nom de compte invalide : minuscules, chiffres, « - » et « _ », sans « root »."
            }
            if !isValidPassword(password) { return "Choisissez un mot de passe." }
            return nil
        }
    }

    /// Un bureau est demandé : disque et mémoire suffisants (avec une taille nulle : non vérifié).
    private static func desktopProblem(
        source: Source, distro: String?, diskGib: UInt64, memoryMib: UInt64, unattended: Bool
    ) -> String? {
        guard source != .iso || unattended, diskGib > 0, memoryMib > 0 else { return nil }
        return LinuxDesktopLogic.problem(
            distro: distro ?? "other", diskGib: diskGib, memoryMib: memoryMib)
    }

    /// Requête de création Linux (`nil` : `problem` n'est pas vide). `macRegional` : langue, fuseau
    /// horaire et clavier du Mac (image cloud ou catalogue) ; sinon ceux de l'image.
    public static func request(
        name: String, source: Source, distro: String, filePath: String?, username: String,
        password: String, cpus: UInt32, memoryMib: UInt64, diskGib: UInt64, engine: EngineChoice,
        catalogImage: CatalogImage? = nil, desktop: Bool = false, autologin: Bool = true,
        macRegional: Bool = true, unattended: Bool = false
    ) -> CreateVmRequest? {
        // L'installation automatique n'existe qu'avec une ISO (mode avancé).
        let auto = unattended && source == .iso
        guard
            problem(
                source: source, filePath: filePath, username: username, password: password,
                catalogImage: catalogImage, desktop: desktop, diskGib: diskGib,
                memoryMib: memoryMib, unattended: auto, distro: distro) == nil
        else { return nil }
        let effectiveDistro = catalogImage?.distro ?? distro
        let desktopValue = LinuxDesktopLogic.requestValue(
            wanted: desktop, source: source, distro: effectiveDistro, unattended: auto)
        if source == .catalog, let image = catalogImage {
            return CreateVmRequest(
                name: name,
                isoPath: nil,
                cpus: cpus,
                memoryMib: memoryMib,
                diskGib: max(diskGib, image.minDiskGib),
                secureBoot: true,
                engine: engine,
                unattended: false,
                linux: LinuxCreateRequest(
                    distro: image.distro, imagePath: nil, catalogId: image.id, username: username,
                    password: password, desktop: desktopValue, noAutologin: !autologin,
                    locale: nil, timezone: nil, keyboard: nil, noRegional: !macRegional)
            )
        }
        let cloud = source == .cloudImage
        return CreateVmRequest(
            name: name,
            isoPath: cloud ? nil : filePath,
            cpus: cpus,
            memoryMib: memoryMib,
            diskGib: diskGib,
            secureBoot: true,
            engine: engine,
            unattended: auto,
            linux: LinuxCreateRequest(
                distro: distro,
                imagePath: cloud ? filePath : nil,
                catalogId: nil,
                username: cloud || auto ? username : nil,
                password: cloud || auto ? password : nil,
                desktop: desktopValue,
                noAutologin: !autologin,
                locale: nil, timezone: nil, keyboard: nil,
                noRegional: !((cloud || auto) && macRegional)
            )
        )
    }
}
