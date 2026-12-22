import Cocoa
import InputMethodKit
import Carbon

/// Last activated controller; the status bar menu acts on it.
final class ControllerRegistry {
    static weak var active: WubiInputController?
}

@objc(WubiInputController)
final class WubiInputController: IMKInputController {
    static let stateChangedNotification = Notification.Name("WubiInputStateChanged")

    private var engine: OpaquePointer?
    private var candidates: IMKCandidates?
    private var currentItems: [NSAttributedString] = []
    private var currentWords: [String] = []
    private var observerTokens: [NSObjectProtocol] = []

    // Quick Shift tap tracking.
    private var shiftDown = false
    private var shiftChord = false
    private var shiftDownAt: Date?
    private var shiftRight = false

    override init!(server: IMKServer!, delegate: Any!, client inputClient: Any!) {
        super.init(server: server, delegate: delegate, client: inputClient)
        if let lexicon = LexiconStore.load() {
            engine = wubi_engine_new_with_lexicon(lexicon)
            if let engine = engine {
                _ = wubi_engine_set_mix(engine, LexiconStore.mixHandle)
                ConfigStore.apply(to: engine)
            }
        }
        let center = NotificationCenter.default
        observerTokens.append(
            center.addObserver(
                forName: ConfigStore.changedNotification, object: nil, queue: .main
            ) { [weak self] _ in
                guard let self = self, let engine = self.engine else { return }
                ConfigStore.apply(to: engine)
                if let client = self.client() {
                    self.refresh(client)
                }
            })
        observerTokens.append(
            center.addObserver(
                forName: LexiconStore.changedNotification, object: nil, queue: .main
            ) { [weak self] _ in
                guard let self = self, let engine = self.engine else { return }
                _ = LexiconStore.load()
                LexiconStore.attach(to: engine)
            })
    }

    deinit {
        for token in observerTokens {
            NotificationCenter.default.removeObserver(token)
        }
        if let engine = engine {
            wubi_engine_free(engine)
        }
    }

    // MARK: - State used by the status bar

    var isChinese: Bool {
        engine.map { wubi_engine_is_chinese($0) } ?? true
    }

    var isFullShape: Bool {
        engine.map { wubi_engine_is_full_shape($0) } ?? false
    }

    var isFullWidthPunct: Bool {
        engine.map { wubi_engine_is_full_width_punct($0) } ?? true
    }

    private func announceState() {
        NotificationCenter.default.post(name: Self.stateChangedNotification, object: nil)
    }

    // MARK: - Candidate window

    private func candidateWindow() -> IMKCandidates? {
        if let candidates = candidates {
            return candidates
        }
        guard let server = self.server() else {
            return nil
        }
        guard let window = IMKCandidates(
            server: server, panelType: IMKCandidatePanelType(kIMKSingleRowSteppingCandidatePanel))
        else {
            return nil
        }
        window.setDismissesAutomatically(false)
        if let font = NSFont.userFont(ofSize: 16) {
            window.setAttributes([NSAttributedString.Key.font: font])
        }
        candidates = window
        return window
    }

    private func takeString(_ pointer: UnsafeMutablePointer<CChar>?) -> String? {
        guard let pointer = pointer else {
            return nil
        }
        defer { wubi_string_free(pointer) }
        return String(cString: pointer)
    }

    // MARK: - Event handling

    override func recognizedEvents(_ sender: Any!) -> Int {
        return Int(NSEvent.EventTypeMask([.keyDown, .keyUp, .flagsChanged]).rawValue)
    }

    override func handle(_ event: NSEvent!, client sender: Any!) -> Bool {
        guard let event = event else {
            return false
        }
        if event.type == .flagsChanged {
            handleFlagsChanged(event)
            return false
        }
        if event.type != .keyDown {
            return false
        }
        guard let engine = engine, let client = sender as? IMKTextInput else {
            return false
        }
        if event.keyCode != 56 && event.keyCode != 60 {
            shiftChord = true
        }

        let modifiers = event.modifierFlags.intersection([.command, .control, .option])
        if !modifiers.isEmpty {
            // Ctrl+. toggles Chinese/English punctuation when the option is on.
            let punctKeyOn =
                ConfigStore.value(
                    of: engine, key: "EnableChineseEnglishPunctuationSwitch", fallback: 1) != 0
            if event.modifierFlags.contains(.control),
                !event.modifierFlags.contains(.command),
                !event.modifierFlags.contains(.option),
                event.charactersIgnoringModifiers == ".",
                punctKeyOn
            {
                _ = wubi_engine_toggle_punct(engine)
                refresh(client)
                announceState()
                return true
            }
            return false
        }

        let composing = wubi_engine_is_composing(engine)
        var consumed = false

        switch event.keyCode {
        case 51:  // Delete / Backspace
            if composing || wubi_engine_is_inline_ascii(engine) {
                _ = wubi_engine_backspace(engine)
                consumed = true
            }
        case 36, 76:  // Return / keypad Enter
            if composing || wubi_engine_is_inline_ascii(engine) {
                _ = wubi_engine_enter(engine)
                consumed = true
            }
        case 53:  // Escape
            if composing {
                _ = wubi_engine_escape(engine)
                consumed = true
            }
        case 49:  // Space
            let shapeKeyOn =
                ConfigStore.value(
                    of: engine, key: "EnableFullHalfWidthSwitchKey", fallback: 0) != 0
            if event.modifierFlags.contains(.shift), !composing, shapeKeyOn,
                wubi_engine_is_chinese(engine)
            {
                _ = wubi_engine_toggle_shape(engine)
                consumed = true
            } else if composing {
                _ = wubi_engine_space(engine)
                consumed = true
            } else if wubi_engine_is_chinese(engine) {
                // Full-width shape commits an ideographic space; otherwise the
                // application inserts the ASCII space.
                let outcome = wubi_engine_handle_char(engine, 0x20)
                consumed = (outcome & UInt32(WUBI_OUTCOME_CONSUMED)) != 0
            }
        case 116:  // Page Up
            if composing {
                _ = wubi_engine_page(engine, -1)
                consumed = true
            }
        case 121:  // Page Down
            if composing {
                _ = wubi_engine_page(engine, 1)
                consumed = true
            }
        case 123, 126:  // Left / Up
            if composing {
                _ = wubi_engine_move_selection(engine, -1)
                consumed = true
            }
        case 125, 124:  // Down / Right
            if composing {
                _ = wubi_engine_move_selection(engine, 1)
                consumed = true
            }
        default:
            let chars = event.charactersIgnoringModifiers ?? ""
            guard chars.count == 1, chars.unicodeScalars.count == 1,
                let scalar = chars.unicodeScalars.first
            else {
                return false
            }
            var value = scalar.value
            if chars.count == 1 && chars.utf8.count == 1 {
                let byte = Array(chars.utf8)[0]
                if byte >= UInt8(ascii: "A") && byte <= UInt8(ascii: "Z") {
                    // Shift+letter still types a Wubi code; Caps Lock outside a
                    // composition is uppercase English and passes through.
                    let capsLock = event.modifierFlags.contains(.capsLock)
                    if !(capsLock && !composing && !wubi_engine_is_inline_ascii(engine)) {
                        value = UInt32(byte + 32)
                    }
                }
            }
            let outcome = wubi_engine_handle_char(engine, value)
            consumed = (outcome & UInt32(WUBI_OUTCOME_CONSUMED)) != 0
        }

        guard consumed else {
            return false
        }
        finishKey(client)
        return true
    }

    /// Handles a quick Shift tap (left: inline English / back; right: commit
    /// and English). A Shift held with another key is not a tap.
    private func handleFlagsChanged(_ event: NSEvent) {
        guard let engine = engine else {
            return
        }
        let down = event.modifierFlags.contains(.shift)
        if down && !shiftDown {
            shiftDown = true
            shiftChord = false
            shiftDownAt = Date()
            shiftRight = event.keyCode == 60
        } else if !down && shiftDown {
            shiftDown = false
            if !shiftChord, let since = shiftDownAt,
                Date().timeIntervalSince(since) < 0.5
            {
                shiftDownAt = nil
                _ = wubi_engine_shift_tap(engine, shiftRight)
                if let client = client() {
                    finishKey(client)
                } else {
                    announceState()
                }
            }
        }
    }

    private func finishKey(_ client: IMKTextInput) {
        guard let engine = engine else {
            return
        }
        if let commit = takeString(wubi_engine_take_commit(engine)) {
            commitText(commit, to: client)
        }
        refresh(client)
        announceState()
    }

    private func commitText(_ text: String, to client: IMKTextInput) {
        client.setMarkedText(
            "",
            selectionRange: NSRange(location: 0, length: 0),
            replacementRange: NSRange(location: NSNotFound, length: 0))
        client.insertText(text, replacementRange: NSRange(location: NSNotFound, length: 0))
    }

    // MARK: - Rendering

    private func refresh(_ client: IMKTextInput) {
        guard let engine = engine else {
            return
        }
        if !wubi_engine_is_composing(engine) {
            client.setMarkedText(
                "",
                selectionRange: NSRange(location: 0, length: 0),
                replacementRange: NSRange(location: NSNotFound, length: 0))
            currentItems = []
            currentWords = []
            candidates?.hide()
            return
        }

        let marked = takeString(wubi_engine_marked_text(engine)) ?? ""
        let attributes: [NSAttributedString.Key: Any] = [
            .underlineStyle: NSUnderlineStyle.single.rawValue,
            .underlineColor: NSColor.textColor,
        ]
        let attributed = NSAttributedString(string: marked, attributes: attributes)
        client.setMarkedText(
            attributed,
            selectionRange: NSRange(location: attributed.length, length: 0),
            replacementRange: NSRange(location: NSNotFound, length: 0))

        let count = wubi_engine_candidate_count(engine)
        if count == 0 {
            currentItems = []
            currentWords = []
            candidates?.hide()
            return
        }
        var items: [NSAttributedString] = []
        var words: [String] = []
        items.reserveCapacity(count)
        words.reserveCapacity(count)
        let wordAttributes: [NSAttributedString.Key: Any] = [
            .font: NSFont.systemFont(ofSize: 16)
        ]
        let hintAttributes: [NSAttributedString.Key: Any] = [
            .font: NSFont.systemFont(ofSize: 11),
            .foregroundColor: NSColor.secondaryLabelColor,
        ]
        for index in 0..<count {
            let item = NSMutableAttributedString()
            let word = takeString(wubi_engine_candidate_word(engine, index)) ?? ""
            words.append(word)
            item.append(NSAttributedString(string: word, attributes: wordAttributes))
            if let hint = takeString(wubi_engine_candidate_hint(engine, index)), !hint.isEmpty {
                item.append(NSAttributedString(string: " \(hint)", attributes: hintAttributes))
            }
            items.append(item)
        }
        currentItems = items
        currentWords = words
        guard let window = candidateWindow() else {
            return
        }
        window.setCandidateData(items)
        window.update()
        if !window.isVisible() {
            window.show(IMKCandidatesLocationHint(kIMKLocateCandidatesBelowHint))
        }
        let selected = wubi_engine_selected(engine)
        if selected < items.count {
            let identifier = window.candidateStringIdentifier(items[selected])
            window.selectCandidate(identifier)
        }
    }

    // MARK: - Status bar actions

    func toggleChineseMode() {
        guard let engine = engine else {
            return
        }
        let target = !wubi_engine_is_chinese(engine)
        _ = wubi_engine_set_chinese(engine, target)
        if let client = client() {
            finishKey(client)
        } else {
            announceState()
        }
    }

    func toggleFullShape() {
        guard let engine = engine else {
            return
        }
        _ = wubi_engine_toggle_shape(engine)
        if let client = client() {
            finishKey(client)
        } else {
            announceState()
        }
    }

    func togglePunctuation() {
        guard let engine = engine else {
            return
        }
        _ = wubi_engine_toggle_punct(engine)
        if let client = client() {
            finishKey(client)
        } else {
            announceState()
        }
    }

    // MARK: - IMKInputController overrides

    override func candidateSelected(_ candidateString: NSAttributedString!) {
        guard let engine = engine, let client = client() else {
            return
        }
        guard let text = candidateString?.string,
            let index = currentItems.firstIndex(where: { $0.string == text })
        else {
            return
        }
        _ = wubi_engine_select_candidate(engine, index)
        finishKey(client)
        announceState()
    }

    override func commitComposition(_ sender: Any!) {
        guard let engine = engine else {
            return
        }
        _ = wubi_engine_composition_terminated(engine)
        if let client = sender as? IMKTextInput {
            if let text = takeString(wubi_engine_take_commit(engine)) {
                commitText(text, to: client)
            }
            refresh(client)
            announceState()
        }
    }

    override func activateServer(_ sender: Any!) {
        ControllerRegistry.active = self
        super.activateServer(sender)
        if let client = sender as? IMKTextInput, let engine = engine {
            ConfigStore.apply(to: engine)
            refresh(client)
        }
        announceState()
    }

    override func deactivateServer(_ sender: Any!) {
        guard let engine = engine else {
            super.deactivateServer(sender)
            return
        }
        _ = wubi_engine_escape(engine)
        shiftDown = false
        shiftChord = false
        shiftDownAt = nil
        if let client = sender as? IMKTextInput {
            refresh(client)
        } else {
            candidates?.hide()
        }
        if ControllerRegistry.active === self {
            ControllerRegistry.active = nil
        }
        super.deactivateServer(sender)
        announceState()
    }
}
