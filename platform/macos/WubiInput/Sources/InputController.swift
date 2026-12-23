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

    private enum PopupMode {
        case candidates
        case association
    }

    private var engine: OpaquePointer?
    private var candidates: IMKCandidates?
    private var currentItems: [NSAttributedString] = []
    /// Maps each displayed item to its engine candidate/association offset.
    /// Separators, the page indicator and the association title are nil.
    private var itemOffsets: [Int?] = []
    private var popupMode: PopupMode?
    private var observerTokens: [NSObjectProtocol] = []
    /// Set when a lexicon swap arrived during a composition and must be
    /// retried once the composition ends.
    private var pendingLexiconAttach = false

    // Quick Shift tap tracking.
    private var shiftDown = false
    private var shiftChord = false
    private var shiftDownAt: Date?
    private var shiftRight = false

    override init!(server: IMKServer!, delegate: Any!, client inputClient: Any!) {
        super.init(server: server, delegate: delegate, client: inputClient)
        if let lexicon = LexiconStore.load() {
            if let created = wubi_engine_new_with_lexicon(lexicon) {
                engine = created
                _ = wubi_engine_set_mix(created, LexiconStore.mixHandle)
                ConfigStore.apply(to: created)
                LearningStore.load(into: created)
                AssociationStoreData.configure(created)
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
                self.pendingLexiconAttach = true
                self.attachPendingLexicon(engine)
                if let client = self.client() {
                    self.refresh(client)
                }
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

    /// Swaps in a pending code-table/user-table snapshot once no composition
    /// is active; `wubi_engine_replace_lexicon` refuses mid-composition.
    private func attachPendingLexicon(_ engine: OpaquePointer) {
        guard pendingLexiconAttach else { return }
        if wubi_engine_is_composing(engine) { return }
        if LexiconStore.attach(to: engine) {
            pendingLexiconAttach = false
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
        LexiconStore.poll()
        attachPendingLexicon(engine)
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
        let inline = wubi_engine_is_inline_ascii(engine)
        let associating = wubi_engine_has_association(engine)
        var consumed = false

        switch event.keyCode {
        case 51:  // Delete / Backspace
            if composing || inline || associating {
                let outcome = wubi_engine_backspace(engine)
                consumed = (outcome & UInt32(WUBI_OUTCOME_CONSUMED)) != 0
            }
        case 36, 76:  // Return / keypad Enter
            if composing || inline {
                _ = wubi_engine_enter(engine)
                consumed = true
            }
        case 53:  // Escape
            if composing || associating {
                let outcome = wubi_engine_escape(engine)
                consumed = (outcome & UInt32(WUBI_OUTCOME_CONSUMED)) != 0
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
                // Association space closes the list; full-width shape commits
                // an ideographic space; otherwise the application inserts it.
                let outcome = wubi_engine_handle_char(engine, 0x20)
                consumed = (outcome & UInt32(WUBI_OUTCOME_CONSUMED)) != 0
            }
        case 116:  // Page Up
            if associating && !composing {
                _ = wubi_engine_association_page(engine, -1)
                consumed = true
            } else if composing {
                _ = wubi_engine_page(engine, -1)
                consumed = true
            }
        case 121:  // Page Down
            if associating && !composing {
                _ = wubi_engine_association_page(engine, 1)
                consumed = true
            } else if composing {
                _ = wubi_engine_page(engine, 1)
                consumed = true
            }
        case 123, 126:  // Left / Up
            if associating && !composing {
                _ = wubi_engine_association_move(engine, -1)
                consumed = true
            } else if composing {
                _ = wubi_engine_move_selection(engine, -1)
                consumed = true
            }
        case 125, 124:  // Down / Right
            if associating && !composing {
                _ = wubi_engine_association_move(engine, 1)
                consumed = true
            } else if composing {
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
                    if !(capsLock && !composing && !inline) {
                        value = UInt32(byte + 32)
                    }
                }
            }
            let outcome = wubi_engine_handle_char(engine, value)
            consumed = (outcome & UInt32(WUBI_OUTCOME_CONSUMED)) != 0
        }

        guard consumed else {
            if associating {
                // The key closed the association list but belongs to the
                // application (e.g. Backspace or an unhandled digit).
                _ = wubi_engine_close_association(engine)
                refresh(client)
                announceState()
            }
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
            LearningStore.save(from: engine)
            EnglishStore.saveLearning(engine)
        }
        attachPendingLexicon(engine)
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
            if wubi_engine_has_association(engine) {
                showAssociationWindow(engine)
            } else {
                hideCandidates()
            }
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
            hideCandidates()
            return
        }
        var items: [NSAttributedString] = []
        var offsets: [Int?] = []
        items.reserveCapacity(count + 5)
        offsets.reserveCapacity(count + 5)
        let wordAttributes: [NSAttributedString.Key: Any] = [
            .font: NSFont.systemFont(ofSize: 16)
        ]
        let hintAttributes: [NSAttributedString.Key: Any] = [
            .foregroundColor: NSColor.secondaryLabelColor,
        ]
        let separatorAttributes: [NSAttributedString.Key: Any] = [
            .foregroundColor: NSColor.tertiaryLabelColor,
        ]
        let controlAttributes: [NSAttributedString.Key: Any] = [
            .font: NSFont.systemFont(ofSize: 14),
            .foregroundColor: NSColor.secondaryLabelColor,
        ]
        for index in 0..<count {
            if wubi_engine_candidate_group_start(engine, index) {
                items.append(NSAttributedString(string: "│", attributes: separatorAttributes))
                offsets.append(nil)
            }
            let word = takeString(wubi_engine_candidate_word(engine, index)) ?? ""
            let item = NSMutableAttributedString()
            item.append(NSAttributedString(string: "\(index + 1). ", attributes: hintAttributes))
            item.append(NSAttributedString(string: word, attributes: wordAttributes))
            if let hint = takeString(wubi_engine_candidate_hint(engine, index)), !hint.isEmpty {
                item.append(NSAttributedString(string: " (\(hint))", attributes: hintAttributes))
            }
            items.append(item)
            offsets.append(index)
        }
        if wubi_engine_has_multiple_pages(engine) {
            let page = wubi_engine_page_index(engine) + 1
            let pages = wubi_engine_page_count(engine)
            items.append(NSAttributedString(string: "◀", attributes: controlAttributes))
            offsets.append(nil)
            items.append(NSAttributedString(string: "\(page)/\(pages)", attributes: hintAttributes))
            offsets.append(nil)
            items.append(NSAttributedString(string: "▶", attributes: controlAttributes))
            offsets.append(nil)
        }
        currentItems = items
        itemOffsets = offsets
        popupMode = .candidates
        presentWindow(engine, selected: Int(wubi_engine_selected(engine)))
    }

    private func showAssociationWindow(_ engine: OpaquePointer) {
        let count = wubi_engine_association_count(engine)
        guard count > 0 else {
            hideCandidates()
            return
        }
        let wordAttributes: [NSAttributedString.Key: Any] = [
            .font: NSFont.systemFont(ofSize: 16)
        ]
        let labelAttributes: [NSAttributedString.Key: Any] = [
            .font: NSFont.systemFont(ofSize: 11),
            .foregroundColor: NSColor.secondaryLabelColor,
        ]
        var items: [NSAttributedString] = []
        var offsets: [Int?] = []
        items.append(NSAttributedString(string: "联想", attributes: labelAttributes))
        offsets.append(nil)
        for index in 0..<count {
            let word = takeString(wubi_engine_association_word(engine, index)) ?? ""
            items.append(
                NSAttributedString(
                    string: "\(index + 1). \(word)", attributes: wordAttributes))
            offsets.append(index)
        }
        currentItems = items
        itemOffsets = offsets
        popupMode = .association
        presentWindow(engine, selected: Int(wubi_engine_association_selected(engine)))
    }

    private func presentWindow(_ engine: OpaquePointer, selected: Int) {
        guard let window = candidateWindow() else {
            return
        }
        window.setCandidateData(currentItems)
        window.update()
        if !window.isVisible() {
            window.show(IMKCandidatesLocationHint(kIMKLocateCandidatesBelowHint))
        }
        if let displayIndex = itemOffsets.firstIndex(where: { $0 == selected }),
            displayIndex < currentItems.count
        {
            let identifier = window.candidateStringIdentifier(currentItems[displayIndex])
            window.selectCandidate(identifier)
        }
    }

    private func hideCandidates() {
        currentItems = []
        itemOffsets = []
        popupMode = nil
        candidates?.hide()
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
        guard let text = candidateString?.string else {
            return
        }
        if text == "◀" || text == "▶" {
            let direction: Int32 = text == "◀" ? -1 : 1
            switch popupMode {
            case .candidates:
                _ = wubi_engine_page(engine, direction)
            case .association:
                _ = wubi_engine_association_page(engine, direction)
            case nil:
                return
            }
            finishKey(client)
            return
        }
        // Labels and separators never reach here; map the displayed item back
        // to its engine offset so duplicate words still pick the right slot.
        guard let displayIndex = currentItems.firstIndex(where: { $0.string == text }),
            displayIndex < itemOffsets.count,
            let offset = itemOffsets[displayIndex]
        else {
            return
        }
        switch popupMode {
        case .candidates:
            _ = wubi_engine_select_candidate(engine, offset)
        case .association:
            _ = wubi_engine_association_select(engine, offset)
        case nil:
            return
        }
        finishKey(client)
    }

    override func commitComposition(_ sender: Any!) {
        guard let engine = engine else {
            return
        }
        if let client = sender as? IMKTextInput {
            _ = wubi_engine_close_association(engine)
            if let text = takeString(wubi_engine_commit(engine)) {
                commitText(text, to: client)
                LearningStore.save(from: engine)
                EnglishStore.saveLearning(engine)
            }
            if let pending = takeString(wubi_engine_take_commit(engine)) {
                commitText(pending, to: client)
            }
            attachPendingLexicon(engine)
            refresh(client)
            announceState()
        } else {
            _ = wubi_engine_composition_terminated(engine)
        }
    }

    override func activateServer(_ sender: Any!) {
        ControllerRegistry.active = self
        super.activateServer(sender)
        if let client = sender as? IMKTextInput, let engine = engine {
            LexiconStore.poll()
            attachPendingLexicon(engine)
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
        _ = wubi_engine_close_association(engine)
        LearningStore.save(from: engine)
        EnglishStore.saveLearning(engine)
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
