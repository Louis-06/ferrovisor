import Carbon.HIToolbox
import Foundation

/// Traduction touche → caractères sur la disposition Mac active (équivalent de `UCKeyTranslate`).
/// Isolée derrière un protocole pour pouvoir tester la logique sans clavier réel.
public protocol KeyLayoutTranslating: AnyObject {
    /// - Parameters:
    ///   - keyCode: code de touche macOS (`kVK_*`).
    ///   - modifierKeyState: modificateurs au format `UCKeyTranslate` (Maj = 2, Verr. maj = 4,
    ///     Option = 8, soit les modificateurs Carbon décalés de 8 bits).
    ///   - deadKeyState: état de touche morte conservé entre deux frappes (0 : aucun).
    /// - Returns: caractères produits et nouvel état de touche morte ; `nil` si la disposition
    ///   n'est pas disponible. Chaîne vide + état ≠ 0 : touche morte en attente.
    func translate(keyCode: UInt16, modifierKeyState: UInt32, deadKeyState: UInt32)
        -> (characters: String, deadKeyState: UInt32)?

    /// Recharge la disposition (changement de source de saisie, prise de focus).
    func reload()
}

/// Décision de frappe en mode « Traduire », avec composition des touches mortes calculée
/// nous-mêmes : `NSEvent.characters` ne compose pas de façon fiable (`^` puis `e` donne « e »).
///
/// L'état de touche morte vit ici, entre les frappes : à remettre à zéro (`reset`) sur perte de
/// focus, frappe positionnelle ou changement de mode.
public final class KeyTranslator {
    private let layout: KeyLayoutTranslating?
    private var deadKeyState: UInt32 = 0

    /// Une touche morte attend sa frappe suivante.
    public var hasPendingDeadKey: Bool { deadKeyState != 0 }

    public init(layout: KeyLayoutTranslating?) { self.layout = layout }

    public func reset() { deadKeyState = 0 }

    /// Recharge la disposition sous-jacente et abandonne toute touche morte en attente.
    public func reloadLayout() {
        layout?.reload()
        reset()
    }

    /// Modificateurs au format `UCKeyTranslate` : Maj, Verr. maj, Option (⌘ et Ctrl restent
    /// positionnels et ne sont jamais transmis).
    public static func modifierKeyState(flags: ModifierSet, capsLock: Bool) -> UInt32 {
        var state: UInt32 = 0
        if flags.contains(.shift) { state |= 1 << 1 }
        if capsLock { state |= 1 << 2 }
        if flags.contains(.option) { state |= 1 << 3 }
        return state
    }

    /// - Parameters:
    ///   - fallbackCharacters: `NSEvent.characters`, utilisé seulement si la disposition n'est
    ///     pas disponible.
    public func decide(
        keyCode: UInt16, flags: ModifierSet, capsLock: Bool, isRepeat: Bool = false,
        fallbackCharacters: String?
    ) -> KeyAction {
        if KeyTranslation.isPositional(keyCode: keyCode, flags: flags) {
            reset()
            return .positional
        }
        // La répétition d'une touche morte ne doit pas la composer avec elle-même.
        if isRepeat, deadKeyState != 0 { return .waitDead }
        guard
            let layout,
            let result = layout.translate(
                keyCode: keyCode,
                modifierKeyState: Self.modifierKeyState(flags: flags, capsLock: capsLock),
                deadKeyState: deadKeyState)
        else {
            reset()
            return KeyTranslation.decide(keyCode: keyCode, characters: fallbackCharacters, flags: flags)
        }
        deadKeyState = result.deadKeyState
        if result.characters.isEmpty {
            return result.deadKeyState != 0 ? .waitDead : .noOutput
        }
        return KeyTranslation.decide(keyCode: keyCode, characters: result.characters, flags: flags)
    }
}

/// Disposition clavier réelle via Text Input Sources + `UCKeyTranslate`.
/// À utiliser depuis le fil principal (les API TIS l'exigent).
public final class SystemKeyLayout: KeyLayoutTranslating, @unchecked Sendable {
    private let inputSourceID: String?
    private let keyboardType: UInt32
    private let lock = NSLock()
    private var layoutData: Data?
    private var observer: NSObjectProtocol?

    /// - Parameter inputSourceID: identifiant d'une disposition fixe (ex.
    ///   `com.apple.keylayout.French`) ; `nil` : la disposition active, suivie dans le temps.
    public init(inputSourceID: String? = nil, keyboardType: UInt32 = UInt32(LMGetKbdType())) {
        self.inputSourceID = inputSourceID
        self.keyboardType = keyboardType
        if inputSourceID == nil {
            observer = DistributedNotificationCenter.default().addObserver(
                forName: NSNotification.Name(kTISNotifySelectedKeyboardInputSourceChanged as String),
                object: nil, queue: .main
            ) { [weak self] _ in self?.reload() }
        }
    }

    deinit {
        if let observer { DistributedNotificationCenter.default().removeObserver(observer) }
    }

    /// Vrai si la disposition a pu être chargée.
    public var isAvailable: Bool { currentLayoutData() != nil }

    public func reload() {
        lock.lock()
        layoutData = nil
        lock.unlock()
    }

    private func currentLayoutData() -> Data? {
        lock.lock()
        defer { lock.unlock() }
        if let layoutData { return layoutData }
        layoutData = Self.loadLayoutData(inputSourceID: inputSourceID)
        return layoutData
    }

    private static func loadLayoutData(inputSourceID: String?) -> Data? {
        var source: TISInputSource?
        if let inputSourceID {
            let filter = [kTISPropertyInputSourceID as String: inputSourceID] as CFDictionary
            let list = TISCreateInputSourceList(filter, true)?.takeRetainedValue() as? [TISInputSource]
            source = list?.first
        } else {
            source = TISCopyCurrentKeyboardLayoutInputSource()?.takeRetainedValue()
        }
        func data(_ s: TISInputSource?) -> Data? {
            guard let s, let raw = TISGetInputSourceProperty(s, kTISPropertyUnicodeKeyLayoutData)
            else { return nil }
            return Unmanaged<CFData>.fromOpaque(raw).takeUnretainedValue() as Data
        }
        if let d = data(source) { return d }
        guard inputSourceID == nil else { return nil }
        return data(TISCopyCurrentASCIICapableKeyboardLayoutInputSource()?.takeRetainedValue())
    }

    public func translate(keyCode: UInt16, modifierKeyState: UInt32, deadKeyState: UInt32)
        -> (characters: String, deadKeyState: UInt32)?
    {
        guard let data = currentLayoutData() else { return nil }
        var state = deadKeyState
        var length = 0
        var chars = [UniChar](repeating: 0, count: 8)
        let status = data.withUnsafeBytes { raw -> OSStatus in
            guard let layout = raw.baseAddress?.assumingMemoryBound(to: UCKeyboardLayout.self)
            else { return OSStatus(paramErr) }
            return UCKeyTranslate(
                layout, keyCode, UInt16(kUCKeyActionDown), modifierKeyState, keyboardType,
                0, &state, chars.count, &length, &chars)
        }
        guard status == noErr else { return nil }
        return (String(utf16CodeUnits: chars, count: length), state)
    }
}
