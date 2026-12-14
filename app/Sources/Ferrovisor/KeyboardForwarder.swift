import AppKit
import FerrovisorKit

/// Traduction du clavier Mac vers l'invité (mode Traduire ou positions physiques), partagée par
/// la fenêtre Écran (`DisplayNSView`) et les fenêtres du mode Cohérence. Le code est celui de
/// la fenêtre Écran, déplacé tel quel : l'état des touches (enfoncées, traduites, touches
/// mortes) vit ici.
@MainActor
final class KeyboardForwarder {
    private let display: VMDisplay
    private var pressedKeys = Set<UInt16>()
    /// Touches consommées par le mode Traduire (caractère envoyé, touche morte en attente) :
    /// leur relâchement ne produit rien côté invité.
    private var translatedKeys = Set<UInt16>()
    private var translating: Bool { display.keyboardMode == .translate }
    /// Composition des touches mortes (UCKeyTranslate sur la disposition Mac active).
    private let keyTranslator = KeyTranslator(layout: SystemKeyLayout())

    /// ⌘ enfoncée sur le Mac, pas encore transmise à Windows (voir `CommandShortcuts`).
    private var pendingCommand: UInt16?

    init(display: VMDisplay) {
        self.display = display
    }

    /// Préférence « ⌘ = Ctrl pour les raccourcis » (⌘C → Ctrl+C…), activée par défaut.
    static let commandToControlKey = "commandShortcutsToControl"
    static var commandToControl: Bool {
        get { UserDefaults.standard.object(forKey: commandToControlKey) as? Bool ?? true }
        set { UserDefaults.standard.set(newValue, forKey: commandToControlKey) }
    }

    /// Envoie ⌘+lettre sous la forme Ctrl+lettre ; `false` si la combinaison n'est pas traduite.
    private func sendControlShortcut(_ event: NSEvent) -> Bool {
        guard Self.commandToControl else { return false }
        let flags = Self.modifierSet(event.modifierFlags)
        guard
            let letter = CommandShortcuts.controlLetter(
                characters: event.charactersIgnoringModifiers, keyCode: event.keyCode, flags: flags)
        else { return false }
        pendingCommand = nil  // ⌘ est consommée : son relâchement ne doit pas ouvrir le menu Démarrer
        let steps = CommandShortcuts.controlSequence(
            letter: translating ? letter : nil, keyCode: event.keyCode, shift: flags.contains(.shift),
            guestPressed: pressedKeys)
        for step in steps { apply(step) }
        for k in CommandShortcuts.guestModifiers { pressedKeys.remove(k) }
        traceDecision("⌘\(letter) -> Ctrl+\(letter)")
        return true
    }

    private func apply(_ step: GuestKeyAction) {
        switch step {
        case .key(let code, let down): display.sendKey(code, down: down)
        case .char(let c): _ = display.sendChar(String(c))
        }
    }

    /// Transmet à Windows une ⌘ restée en attente, avant une autre touche (Win+E, Win+D…).
    private func materializeCommand() {
        if let c = pendingCommand {
            pendingCommand = nil
            press(c)
        }
    }

    /// `FV_DEBUG_KEYS=1` : trace chaque touche reçue (code macOS + modificateurs) sur stderr.
    private static let debugKeys = ProcessInfo.processInfo.environment["FV_DEBUG_KEYS"] == "1"

    private func traceKey(_ kind: String, _ event: NSEvent) {
        guard Self.debugKeys else { return }
        let line = String(
            format: "[touches] %@ code=0x%02X flags=0x%08lX\n", kind, event.keyCode,
            event.modifierFlags.rawValue)
        FileHandle.standardError.write(Data(line.utf8))
    }

    private func traceDecision(_ text: String) {
        guard Self.debugKeys else { return }
        FileHandle.standardError.write(Data("[touches]   -> \(text)\n".utf8))
    }

    /// Le focus est pris : disposition à relire, modificateurs à réconcilier.
    func focusGained() {
        keyTranslator.reloadLayout()  // la disposition a pu changer pendant l'absence de focus
        syncModifiers(NSEvent.modifierFlags, pressMissing: !translating)
    }

    /// Relâche toutes les touches côté invité (perte du focus, fin de capture).
    func releaseAll() {
        for k in pressedKeys { display.sendKey(k, down: false) }
        pressedKeys.removeAll()
        translatedKeys.removeAll()
        pendingCommand = nil
        keyTranslator.reset()
    }

    func keyDown(_ event: NSEvent) {
        traceKey("down", event)
        let code = event.keyCode
        if sendControlShortcut(event) {
            translatedKeys.insert(code)  // pas de relâchement à renvoyer
            return
        }
        materializeCommand()
        if translating {
            // Les caractères sont calculés par UCKeyTranslate (NSEvent.characters ne compose pas
            // de façon fiable les touches mortes) ; `characters` ne sert que de repli.
            let flags = event.modifierFlags
            switch keyTranslator.decide(
                keyCode: code, flags: Self.modifierSet(flags), capsLock: flags.contains(.capsLock),
                isRepeat: event.isARepeat, fallbackCharacters: event.characters)
            {
            case .waitDead:
                traceDecision("touche morte en attente")
                translatedKeys.insert(code)
                return
            case .noOutput:
                traceDecision("aucun caractère")
                translatedKeys.insert(code)
                return
            case .characters(let text):
                // Une répétition renvoie la séquence : l'invité ne peut pas répéter une touche
                // qu'on relâche aussitôt.
                releaseGuestShiftOption()
                var sent = 0
                // Forme composée (NFC) : l'invité attend « é », pas « e » + accent combinant.
                for scalar in text.precomposedStringWithCanonicalMapping.unicodeScalars
                where display.sendChar(String(scalar)) {
                    sent += 1
                }
                if sent > 0 {
                    traceDecision("traduit \(text.debugDescription)")
                    translatedKeys.insert(code)
                    return
                }
                traceDecision("caractère inconnu \(text.debugDescription) : repli positionnel")
            case .positional:
                traceDecision("positionnel")
            }
        } else {
            keyTranslator.reset()
        }
        guard !event.isARepeat else { return }  // la répétition est gérée par l'invité
        syncModifiers(event.modifierFlags)
        press(code)
    }

    func keyUp(_ event: NSEvent) {
        traceKey("up", event)
        // Touche traduite : l'appui et le relâchement ont déjà été envoyés.
        if translatedKeys.remove(event.keyCode) != nil { return }
        syncModifiers(event.modifierFlags, pressMissing: !translating)
        release(event.keyCode)
    }

    /// Maj et Option enfoncés côté invité par une frappe positionnelle : à relâcher avant un
    /// caractère traduit, qui porte lui-même ses modificateurs.
    private func releaseGuestShiftOption() {
        for code: UInt16 in [0x38, 0x3C, 0x3A, 0x3D] where pressedKeys.contains(code) {
            release(code)
        }
    }

    static func modifierSet(_ flags: NSEvent.ModifierFlags) -> ModifierSet {
        var set: ModifierSet = []
        if flags.contains(.shift) { set.insert(.shift) }
        if flags.contains(.control) { set.insert(.control) }
        if flags.contains(.option) { set.insert(.option) }
        if flags.contains(.command) { set.insert(.command) }
        return set
    }

    /// Réconcilie les modificateurs de l'invité avec ceux de l'événement : un `flagsChanged`
    /// peut manquer (Maj tenue avant la prise du focus, frappes synthétiques).
    /// `pressMissing: false` : ne fait que relâcher (mode Traduire : Maj/Option ne sont appuyés
    /// que juste avant une frappe positionnelle).
    private func syncModifiers(_ flags: NSEvent.ModifierFlags, pressMissing: Bool = true) {
        for e in ModifierSync.reconcile(flags: Self.modifierSet(flags), pressed: pressedKeys) {
            if e.down {
                if pressMissing { press(e.code) }
            } else {
                release(e.code)
            }
        }
    }

    /// Raccourcis ⌘ et autres équivalents de menu : tout va à l'invité. `false` : événement non
    /// traité (à laisser au Mac).
    func performKeyEquivalent(_ event: NSEvent) -> Bool {
        guard event.type == .keyDown else { return false }
        // ⌘C, ⌘V… deviennent Ctrl+C, Ctrl+V… : avant les menus (⌘N, ⌘W…), sauf ⌘Q, ⌘H, ⌘M.
        if sendControlShortcut(event) { return true }
        // Les raccourcis des menus de l'app (⌃⌘C Cohérence…) passent avant l'invité.
        if Self.menuOwns(event), NSApp.mainMenu?.performKeyEquivalent(with: event) == true {
            return true
        }
        // Mode Traduire : seuls ⌘ et Ctrl sont des raccourcis ; le reste passe par `keyDown`.
        if translating, !event.modifierFlags.contains(.command),
            !event.modifierFlags.contains(.control)
        {
            return false
        }
        if !event.isARepeat {
            materializeCommand()
            syncModifiers(event.modifierFlags)
            // macOS n'envoie pas de keyUp pour les combinaisons ⌘ : on relâche tout de suite.
            display.sendKey(event.keyCode, down: true)
            display.sendKey(event.keyCode, down: false)
        }
        return true
    }

    /// Actions d'édition standard : ⌘C, ⌘V… restent à l'invité (ce sont ses raccourcis).
    private static let guestEditActions: Set<Selector> = [
        #selector(NSText.copy(_:)), #selector(NSText.cut(_:)), #selector(NSText.paste(_:)),
        #selector(NSText.selectAll(_:)), #selector(NSText.delete(_:)),
        Selector(("undo:")), Selector(("redo:")), Selector(("pasteAsPlainText:")),
    ]

    /// Un élément activé du menu principal de l'app a ce raccourci (hors édition standard).
    static func menuOwns(_ event: NSEvent) -> Bool {
        guard let menu = NSApp.mainMenu,
            let key = event.charactersIgnoringModifiers?.lowercased(), !key.isEmpty
        else { return false }
        let wanted = event.modifierFlags.intersection([.command, .control, .option, .shift])
        func search(_ m: NSMenu) -> Bool {
            for item in m.items {
                if let sub = item.submenu, search(sub) { return true }
                guard item.isEnabled, !item.isHidden, !item.keyEquivalent.isEmpty,
                    item.keyEquivalent.lowercased() == key
                else { continue }
                let mask = item.keyEquivalentModifierMask.intersection([
                    .command, .control, .option, .shift,
                ])
                if mask == wanted {
                    if let a = item.action, guestEditActions.contains(a) { continue }
                    return true
                }
            }
            return false
        }
        return search(menu)
    }

    private func press(_ code: UInt16) {
        pressedKeys.insert(code)
        display.sendKey(code, down: true)
    }

    private func release(_ code: UInt16) {
        pressedKeys.remove(code)
        display.sendKey(code, down: false)
    }

    /// Bits « dépendants du périphérique » de `modifierFlags` (NX_DEVICE*KEYMASK).
    private static let deviceMasks: [UInt16: UInt] = [
        0x38: 0x0002, 0x3C: 0x0004,  // Maj gauche / droite
        0x3B: 0x0001, 0x3E: 0x2000,  // Ctrl gauche / droite
        0x3A: 0x0020, 0x3D: 0x0040,  // Option gauche / droite
        0x37: 0x0008, 0x36: 0x0010,  // Cmd gauche / droite
    ]

    /// Renvoie `true` quand Ctrl + Option sont tenus ensemble (l'appelant rend alors le clavier
    /// et la souris au Mac).
    func flagsChanged(_ event: NSEvent) -> Bool {
        traceKey("flags", event)
        let code = event.keyCode
        if Self.commandToControl, CommandShortcuts.commandKeys.contains(code) {
            let down = event.modifierFlags.rawValue & (Self.deviceMasks[code] ?? 0) != 0
            let r = CommandShortcuts.commandChange(
                code: code, down: down, pending: pendingCommand, guestPressed: pressedKeys)
            pendingCommand = r.pending
            for step in r.actions { apply(step) }
            if !down { pressedKeys.remove(code) }
        } else if translating && (code == 0x39 || [0x38, 0x3C, 0x3A, 0x3D].contains(code)) {
            // Mode Traduire : Verr. maj. n'est pas transmis (les majuscules sont envoyées avec
            // Maj explicite) ; Maj/Option ne sont qu'enregistrés localement, sauf relâchement.
            if code != 0x39 { syncModifiers(event.modifierFlags, pressMissing: false) }
        } else if code == 0x39 {  // Verr. maj. : bascule, on envoie un appui bref
            display.sendKey(code, down: true)
            display.sendKey(code, down: false)
        } else if let mask = Self.deviceMasks[code] {
            if event.modifierFlags.rawValue & mask != 0 { press(code) } else { release(code) }
        }
        let flags = event.modifierFlags
        return flags.contains(.control) && flags.contains(.option)
    }
}
