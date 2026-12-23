import Foundation

/// Logique pure des réglages d'écran d'une VM (étape 20a) : liste des résolutions proposées,
/// saisie personnalisée, cible demandée au contrôleur de redimensionnement, texte de résumé.
/// Les bornes et l'arrondi (largeur multiple de 8, 640×480 à 5120×2880, 3840×2400 pixels au
/// plus) viennent du cœur Rust (`normalizeResolution`) : une seule source de vérité.
public enum DisplaySettingsLogic {
    /// Échelles de l'invité proposées (en %).
    public static let scales = [100, 125, 150, 200]

    /// Ce que l'écran de la VM doit viser.
    public struct Target: Equatable, Sendable {
        /// Résolution mémorisée, imposée seulement en mode fixe ; `nil` : aucune choisie (en mode
        /// fixe, la résolution de l'invité n'est alors pas touchée : ancien réglage).
        public var fixedSize: PixelSize?
        /// Échelle de l'invité imposée (%) ; `nil` : automatique.
        public var scalePercent: Int?

        public init(fixedSize: PixelSize?, scalePercent: Int?) {
            self.fixedSize = fixedSize
            self.scalePercent = scalePercent
        }
    }

    /// Cible issue de la configuration de la VM. La résolution mémorisée est toujours reprise :
    /// c'est le mode (fixe ou ajusté) qui décide si elle est imposée, ce qui permet de basculer
    /// d'un mode à l'autre sans la perdre.
    public static func target(
        fixedWidth: UInt32?, fixedHeight: UInt32?, scalePercent: UInt32?
    ) -> Target {
        var size: PixelSize?
        if let w = fixedWidth, let h = fixedHeight {
            size = PixelSize(width: Int(w), height: Int(h))
        }
        return Target(fixedSize: size, scalePercent: scalePercent.map(Int.init))
    }

    /// Résolutions proposées : courantes (cœur Rust) + tailles natives des écrans du Mac (en
    /// pixels, déjà ajustées), sans doublon, de la plus petite à la plus grande surface.
    /// `normalize` ramène une taille à une résolution valide ou la refuse (`nil`).
    public static func presets(
        common: [PixelSize], macScreens: [PixelSize],
        normalize: (PixelSize) -> PixelSize? = { normalized($0) }
    ) -> [PixelSize] {
        var seen = Set<String>()
        var out: [PixelSize] = []
        for s in common + macScreens {
            guard let n = normalize(s) else { continue }
            if seen.insert(n.description).inserted { out.append(n) }
        }
        return out.sorted {
            ($0.width * $0.height, $0.width) < ($1.width * $1.height, $1.width)
        }
    }

    /// Valide une taille par le cœur Rust.
    public static func normalized(_ size: PixelSize) -> PixelSize? {
        guard size.width > 0, size.height > 0,
            let r = try? normalizeResolution(width: UInt32(size.width), height: UInt32(size.height))
        else { return nil }
        return PixelSize(width: Int(r.width), height: Int(r.height))
    }

    public enum InputError: Error, Equatable, Sendable {
        case notANumber
        case rejected(String)

        public var message: String {
            switch self {
            case .notANumber: return String(localized: "Saisissez deux nombres entiers (largeur et hauteur).")
            case .rejected(let m): return m
            }
        }
    }

    /// Saisie personnalisée : deux nombres, validés (et ajustés) par `validate`.
    public static func parseCustom(
        width: String, height: String,
        validate: (UInt32, UInt32) throws -> PixelSize = { w, h in
            let r = try normalizeResolution(width: w, height: h)
            return PixelSize(width: Int(r.width), height: Int(r.height))
        }
    ) -> Result<PixelSize, InputError> {
        guard let w = UInt32(width.trimmingCharacters(in: .whitespaces)),
            let h = UInt32(height.trimmingCharacters(in: .whitespaces))
        else { return .failure(.notANumber) }
        do {
            return .success(try validate(w, h))
        } catch let e as FvError {
            return .failure(.rejected(Self.text(of: e)))
        } catch {
            return .failure(.rejected(error.localizedDescription))
        }
    }

    private static func text(of e: FvError) -> String {
        if case .InvalidConfig(let m) = e { return m }
        return "\(e)"
    }

    /// Libellé d'une résolution dans les menus : « 1920×1080 ».
    public static func label(_ s: PixelSize) -> String { "\(s.width)×\(s.height)" }

    /// Libellé d'une échelle : « Automatique » ou « 150 % ».
    public static func scaleLabel(_ percent: Int?) -> String {
        percent.map { "\($0) %" } ?? String(localized: "Automatique")
    }

    /// Phrase d'état sous les réglages, selon la VM (arrêtée ou en marche) et le mode.
    public static func note(fixed: Bool, running: Bool, gpu3d: Bool, isLinux: Bool) -> String {
        var lines: [String] = []
        if fixed {
            lines.append(
                running
                    ? String(localized: "Appliquée tout de suite à la VM ; la fenêtre met l'écran à l'échelle (bandes noires si les proportions diffèrent).")
                    : String(localized: "Prise au démarrage : le GPU virtuel l'annonce déjà (EDID) au firmware et au premier affichage.")
            )
        } else {
            lines.append(String(localized: "La résolution suit la taille de la fenêtre Écran."))
        }
        if gpu3d && !isLinux {
            lines.append(
                String(localized: "3D (viogpu3d) : Windows reste en 1024×768 jusqu'à l'ouverture de session, puis prend la résolution.")
            )
        }
        return lines.joined(separator: " ")
    }

    /// Modification à envoyer au cœur Rust (`nil` : champ inchangé). `autoScale` revient à
    /// l'échelle automatique.
    public static func change(
        resize: DisplayResize? = nil, size: PixelSize? = nil, scalePercent: Int? = nil,
        autoScale: Bool = false, retina: Bool? = nil
    ) -> DisplayChange {
        DisplayChange(
            resize: resize, width: size.map { UInt32($0.width) },
            height: size.map { UInt32($0.height) },
            scalePercent: autoScale ? nil : scalePercent.map(UInt32.init), autoScale: autoScale,
            retina: retina)
    }
}
