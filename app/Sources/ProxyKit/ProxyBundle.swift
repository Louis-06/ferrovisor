import CryptoKit
import Foundation
import ImageIO
import UniformTypeIdentifiers

// Bundles relais du Dock (phase 6b) : un `.app` minimal par application Windows, dans
// `~/Library/Application Support/Ferrovisor/AppProxies/<vm>/<hash>/<Nom>.app` (le Dock affiche le
// nom du fichier .app : le dossier `<hash>` garde un chemin stable, le nom change avec l'application). L'exécutable est
// commun (`FerrovisorAppProxy`, copié dans chaque bundle) ; l'Info.plist porte le nom et
// l'identifiant ; l'icône (`AppIcon.icns`) vient du PNG de l'agent. Signature ad hoc.

public enum ProxyBundle {
    /// Nom de l'exécutable dans chaque bundle.
    public static let executableName = "FerrovisorAppProxy"
    public static let identifierPrefix = "io.github.ferrovisor.proxy"

    /// Empreinte courte et stable d'une clé d'application (16 hexadécimaux).
    public static func hash(key: String) -> String {
        sha256Hex(Data(key.utf8)).prefix(16).lowercased()
    }

    public static func sha256Hex(_ data: Data) -> String {
        SHA256.hash(data: data).map { String(format: "%02x", $0) }.joined()
    }

    /// Dossier stable d'une application (par hash) : contient un seul bundle, nommé d'après elle.
    public static func appDirectory(support: URL, vm: String, key: String) -> URL {
        ProxyPaths.proxiesDirectory(support: support, vm: vm)
            .appendingPathComponent(hash(key: key), isDirectory: true)
    }

    /// Nom de fichier du bundle : le Dock affiche ce nom (sans `.app`) dans l'info-bulle. Le nom
    /// de l'application nettoyé pour le système de fichiers (`/` et `:` interdits, pas de point
    /// initial, espaces compactés, 100 caractères au plus) ; « Application Windows » à défaut.
    public static func fileName(forName name: String) -> String {
        var text = ""
        for scalar in name.unicodeScalars {
            if scalar == "/" || scalar == ":" || scalar == "\\" {
                text.unicodeScalars.append("-")
            } else if scalar.properties.generalCategory == .control
                || scalar.properties.generalCategory == .format
            {
                text.unicodeScalars.append(" ")
            } else {
                text.unicodeScalars.append(scalar)
            }
        }
        var words = text.split(whereSeparator: { $0 == " " || $0 == "\t" }).joined(separator: " ")
        while words.hasPrefix(".") { words.removeFirst() }
        if words.lowercased().hasSuffix(".app") { words.removeLast(4) }
        words = words.trimmingCharacters(in: .whitespaces)
        if words.count > 100 { words = String(words.prefix(100)).trimmingCharacters(in: .whitespaces) }
        return words.isEmpty ? "Application Windows" : words
    }

    /// Chemin du bundle d'une application : dossier stable par hash, nom de fichier = nom de
    /// l'application.
    public static func bundleURL(support: URL, vm: String, key: String, name: String) -> URL {
        appDirectory(support: support, vm: vm, key: key)
            .appendingPathComponent("\(fileName(forName: name)).app", isDirectory: true)
    }

    /// Supprime les bundles obsolètes d'une application : l'ancien `<hash>.app` (avant le nom
    /// lisible) et tout autre `.app` du dossier `<hash>` que `keep` (nom changé). À ne pas appeler
    /// pendant que le relais obsolète tourne.
    public static func removeStale(support: URL, vm: String, key: String, keep: URL?) {
        let fm = FileManager.default
        let dir = appDirectory(support: support, vm: vm, key: key)
        let legacy = ProxyPaths.proxiesDirectory(support: support, vm: vm)
            .appendingPathComponent("\(hash(key: key)).app", isDirectory: true)
        try? fm.removeItem(at: legacy)
        let items = (try? fm.contentsOfDirectory(at: dir, includingPropertiesForKeys: nil)) ?? []
        for item in items where item.pathExtension == "app" && item.standardizedFileURL != keep?.standardizedFileURL {
            try? fm.removeItem(at: item)
        }
    }

    public static func identifier(vm: String, key: String) -> String {
        "\(identifierPrefix).\(ProxyPaths.slug(vm)).\(hash(key: key))"
    }

    /// Ce que décrit un bundle relais.
    public struct Spec: Equatable, Sendable {
        public var vm: String
        public var key: String
        /// Nom de l'application Windows (affiché dans le Dock).
        public var name: String
        /// Empreinte du PNG de l'icône (vide : pas d'icône).
        public var iconDigest: String
        /// Empreinte de l'exécutable commun (un relais obsolète est regénéré).
        public var executableDigest: String

        public init(vm: String, key: String, name: String, iconDigest: String, executableDigest: String) {
            self.vm = vm
            self.key = key
            self.name = name
            self.iconDigest = iconDigest
            self.executableDigest = executableDigest
        }

        public var hasIcon: Bool { !iconDigest.isEmpty }
    }

    /// Info.plist du bundle (XML).
    public static func infoPlist(_ spec: Spec) -> Data {
        var plist: [String: Any] = [
            "CFBundleIdentifier": identifier(vm: spec.vm, key: spec.key),
            "CFBundleName": spec.name,
            "CFBundleDisplayName": spec.name,
            "CFBundleExecutable": executableName,
            "CFBundlePackageType": "APPL",
            "CFBundleShortVersionString": "1.0",
            "CFBundleVersion": "1",
            "LSMinimumSystemVersion": "15.0",
            "LSUIElement": false,
            "NSHighResolutionCapable": true,
            "NSPrincipalClass": "NSApplication",
            "CFBundleDevelopmentRegion": "fr",
            // Pour reconnaître un bundle à jour (voir `isCurrent`).
            "FVProxyKey": spec.key,
            "FVProxyVM": spec.vm,
            "FVExecutableDigest": spec.executableDigest,
            "FVIconDigest": spec.iconDigest,
        ]
        if spec.hasIcon { plist["CFBundleIconFile"] = "AppIcon" }
        return
            (try? PropertyListSerialization.data(
                fromPropertyList: plist, format: .xml, options: 0)) ?? Data()
    }

    /// Le bundle déjà présent à `url` correspond-il à `spec` (nom, identifiant, icône,
    /// exécutable) ? Sinon il faut le regénérer.
    public static func isCurrent(at url: URL, _ spec: Spec) -> Bool {
        let plistURL = url.appendingPathComponent("Contents/Info.plist")
        guard let data = try? Data(contentsOf: plistURL),
            let old = try? PropertyListSerialization.propertyList(from: data, format: nil)
                as? NSDictionary,
            let new = try? PropertyListSerialization.propertyList(from: infoPlist(spec), format: nil)
                as? NSDictionary
        else { return false }
        guard old == new else { return false }
        let fm = FileManager.default
        let exe = url.appendingPathComponent("Contents/MacOS/\(executableName)")
        guard fm.isExecutableFile(atPath: exe.path) else { return false }
        if spec.hasIcon {
            return fm.fileExists(
                atPath: url.appendingPathComponent("Contents/Resources/AppIcon.icns").path)
        }
        return true
    }

    public enum BuildError: Error, Equatable {
        case noExecutable
        case codesign(String)
    }

    /// Crée (ou remplace) le bundle de `spec` à `bundleURL(support:vm:key:name:)`, le signe (ad hoc) et
    /// supprime les bundles obsolètes de la même application (ancien nom, ancien format).
    /// `icon` : PNG de l'agent. À ne pas appeler pendant que ce relais tourne. Bloquant
    /// (`codesign`) : à lancer hors du fil principal. Renvoie l'URL du bundle.
    @discardableResult
    public static func write(
        _ spec: Spec, support: URL, executable: URL, icon: Data?, sign: Bool = true
    ) throws -> URL {
        let fm = FileManager.default
        guard fm.isExecutableFile(atPath: executable.path) else { throw BuildError.noExecutable }
        let final = bundleURL(support: support, vm: spec.vm, key: spec.key, name: spec.name)
        let parent = final.deletingLastPathComponent()
        try fm.createDirectory(at: parent, withIntermediateDirectories: true)
        // Construit à côté puis remplace : jamais de bundle à moitié écrit au chemin stable.
        let temp = parent.appendingPathComponent(
            ".\(final.lastPathComponent).\(ProcessInfo.processInfo.processIdentifier).tmp",
            isDirectory: true)
        try? fm.removeItem(at: temp)
        defer { try? fm.removeItem(at: temp) }
        let macOS = temp.appendingPathComponent("Contents/MacOS", isDirectory: true)
        let resources = temp.appendingPathComponent("Contents/Resources", isDirectory: true)
        try fm.createDirectory(at: macOS, withIntermediateDirectories: true)
        try fm.createDirectory(at: resources, withIntermediateDirectories: true)
        try fm.copyItem(at: executable, to: macOS.appendingPathComponent(executableName))
        try infoPlist(spec).write(to: temp.appendingPathComponent("Contents/Info.plist"))
        if spec.hasIcon, let icon, let icns = IconFile.icns(fromPNG: icon) {
            try icns.write(to: resources.appendingPathComponent("AppIcon.icns"))
        }
        if sign { try codesign(temp) }
        if fm.fileExists(atPath: final.path) { try fm.removeItem(at: final) }
        try fm.moveItem(at: temp, to: final)
        removeStale(support: support, vm: spec.vm, key: spec.key, keep: final)
        return final
    }

    static func codesign(_ url: URL) throws {
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/usr/bin/codesign")
        p.arguments = ["--force", "-s", "-", url.path]
        let err = Pipe()
        p.standardError = err
        p.standardOutput = FileHandle.nullDevice
        try p.run()
        p.waitUntilExit()
        if p.terminationStatus != 0 {
            let text = String(data: err.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8)
            throw BuildError.codesign(text ?? "code \(p.terminationStatus)")
        }
    }
}

/// Fichiers d'icône : empaquetage `.icns` (pur) et mise à l'échelle des PNG (ImageIO).
public enum IconFile {
    /// Types d'entrée `.icns` PNG : taille en pixels → code.
    public static let pngTypes: [(code: String, pixels: Int)] = [
        ("ic07", 128), ("ic08", 256), ("ic09", 512),
    ]

    /// Assemble un `.icns` : en-tête `icns` + longueur totale, puis chaque entrée (code, longueur,
    /// PNG), le tout en gros-boutiste.
    public static func pack(_ entries: [(code: String, png: Data)]) -> Data {
        var body = Data()
        for e in entries {
            body.append(contentsOf: Array(e.code.utf8.prefix(4)))
            body.append(bigEndian: UInt32(e.png.count + 8))
            body.append(e.png)
        }
        var out = Data("icns".utf8)
        out.append(bigEndian: UInt32(body.count + 8))
        out.append(body)
        return out
    }

    /// `.icns` (128, 256 et 512 px) fait du PNG de l'agent ; `nil` si l'image est illisible.
    public static func icns(fromPNG png: Data) -> Data? {
        guard let src = CGImageSourceCreateWithData(png as CFData, nil),
            let image = CGImageSourceCreateImageAtIndex(src, 0, nil)
        else { return nil }
        var entries: [(code: String, png: Data)] = []
        for (code, pixels) in pngTypes {
            guard let data = scaledPNG(image, pixels: pixels) else { return nil }
            entries.append((code, data))
        }
        return pack(entries)
    }

    /// PNG carré de `pixels` px (image centrée, proportions conservées, fond transparent).
    public static func scaledPNG(_ image: CGImage, pixels: Int) -> Data? {
        guard
            let ctx = CGContext(
                data: nil, width: pixels, height: pixels, bitsPerComponent: 8, bytesPerRow: 0,
                space: CGColorSpaceCreateDeviceRGB(),
                bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
        else { return nil }
        ctx.interpolationQuality = .high
        let w = Double(image.width)
        let h = Double(image.height)
        let scale = min(Double(pixels) / w, Double(pixels) / h)
        let rect = CGRect(
            x: (Double(pixels) - w * scale) / 2, y: (Double(pixels) - h * scale) / 2,
            width: w * scale, height: h * scale)
        ctx.draw(image, in: rect)
        guard let scaled = ctx.makeImage() else { return nil }
        let out = NSMutableData()
        guard
            let dest = CGImageDestinationCreateWithData(
                out, UTType.png.identifier as CFString, 1, nil)
        else { return nil }
        CGImageDestinationAddImage(dest, scaled, nil)
        guard CGImageDestinationFinalize(dest) else { return nil }
        return out as Data
    }
}

extension Data {
    fileprivate mutating func append(bigEndian value: UInt32) {
        append(contentsOf: [
            UInt8(value >> 24 & 0xFF), UInt8(value >> 16 & 0xFF), UInt8(value >> 8 & 0xFF),
            UInt8(value & 0xFF),
        ])
    }
}
