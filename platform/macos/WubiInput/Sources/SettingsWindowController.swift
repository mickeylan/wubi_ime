import Cocoa

/// Independent preferences window for the basic options. Every control writes
/// through `ConfigStore`, which persists to UserDefaults and notifies live
/// controllers and the headless option engine.
final class SettingsWindowController: NSObject {
    static let shared = SettingsWindowController()

    private struct ToggleSpec {
        let key: String
        let title: String
    }

    private struct PopupSpec {
        let key: String
        let title: String
        let options: [(title: String, value: UInt32)]
    }

    private let toggles: [ToggleSpec] = [
        ToggleSpec(key: "PinyinMixEnable", title: "五笔拼音混输"),
        ToggleSpec(key: "Wubi Auto-finalize Enable", title: "四码自动上屏"),
        ToggleSpec(key: "WubiAutoFinalizeForMixEnable", title: "混输时四码自动上屏"),
        ToggleSpec(key: "WubiCodingForPinyinCandEnabled", title: "拼音候选后显示五笔编码"),
        ToggleSpec(key: "WubiPinyinForWubiCandEnabled", title: "五笔候选后显示拼音"),
        ToggleSpec(
            key: "Enable Wubi Intelligent Punctuation Adjustment", title: "数字后的 . : 保持半角"),
        ToggleSpec(key: "EnableFullHalfWidthSwitchKey", title: "Shift+Space 切换全角/半角"),
        ToggleSpec(key: "EnableChineseEnglishPunctuationSwitch", title: "Ctrl+. 切换中/英文标点"),
        ToggleSpec(key: "GroupCandidates", title: "候选分组显示"),
        ToggleSpec(key: "DedupCandidates", title: "候选去重"),
        ToggleSpec(key: "Default Mode", title: "新会话默认英文模式"),
        ToggleSpec(key: "AlwaysCommitFourCode", title: "四码必上屏（不唯一也上屏首选）"),
        ToggleSpec(key: "FinalizeAtFifthKey", title: "第五码顶屏"),
        ToggleSpec(key: "AssociationEnable", title: "词语联想"),
        ToggleSpec(key: "AssociationChainEnable", title: "连续联想"),
        ToggleSpec(key: "AssociationSingleEnable", title: "单字联想"),
        ToggleSpec(key: "AssociationLearnEnable", title: "联想学习"),
        ToggleSpec(key: "EnglishEnable", title: "英文混输"),
        ToggleSpec(key: "EnglishRawEnable", title: "英文原文兜底"),
        ToggleSpec(key: "EnglishCandidatesEnable", title: "英文前缀补全"),
        ToggleSpec(key: "EnglishProtectEnable", title: "英文前缀保护"),
        ToggleSpec(key: "EnglishSpaceEnable", title: "选定英文词后加空格"),
        ToggleSpec(key: "EnglishCaseEnable", title: "保留英文惯用大小写"),
        ToggleSpec(key: "EnglishLearnEnable", title: "学习选中的英文词"),
    ]

    private let popups: [PopupSpec] = [
        PopupSpec(
            key: "MaxCandidates", title: "每页候选数",
            options: (3...9).map { ("\($0)", UInt32($0)) }),
        PopupSpec(
            key: "WubiEnterKeyAction", title: "回车键行为",
            options: [("上屏首选候选", 2), ("上屏原始编码", 0), ("清除编码", 1)]),
        PopupSpec(
            key: "CandidateOrder", title: "候选排序",
            options: [("五笔优先", 0), ("拼音优先", 1), ("频率优先", 2)]),
        PopupSpec(
            key: "AssociationSize", title: "联想每页候选数",
            options: (3...9).map { ("\($0)", UInt32($0)) }),
        PopupSpec(
            key: "EnglishMode", title: "英文优先级",
            options: [("五笔优先", 0), ("智能优先", 1), ("英语优先", 2)]),
    ]

    private var window: NSWindow?
    private var toggleButtons: [NSButton] = []
    private var popupButtons: [NSPopUpButton] = []
    private var pinyinStatus: NSTextField?

    func show() {
        if window == nil {
            buildWindow()
        }
        reload()
        NSApp.activate(ignoringOtherApps: true)
        window?.makeKeyAndOrderFront(nil)
    }

    private func separator() -> NSBox {
        let box = NSBox()
        box.boxType = .separator
        return box
    }

    private func buildWindow() {
        let content = NSStackView()
        content.orientation = .vertical
        content.alignment = .leading
        content.spacing = 8
        content.edgeInsets = NSEdgeInsets(top: 16, left: 20, bottom: 16, right: 20)

        let title = NSTextField(labelWithString: "五笔输入法设置")
        title.font = NSFont.boldSystemFont(ofSize: 15)
        content.addArrangedSubview(title)

        let pinyinNote = NSTextField(labelWithString: "")
        pinyinNote.font = NSFont.systemFont(ofSize: 11)
        pinyinNote.textColor = .secondaryLabelColor
        pinyinStatus = pinyinNote
        content.addArrangedSubview(pinyinNote)

        for (index, spec) in popups.enumerated() {
            let row = NSStackView()
            row.orientation = .horizontal
            row.spacing = 8
            let label = NSTextField(labelWithString: spec.title)
            label.widthAnchor.constraint(equalToConstant: 160).isActive = true
            row.addArrangedSubview(label)
            let popup = NSPopUpButton(frame: .zero, pullsDown: false)
            popup.addItems(withTitles: spec.options.map(\.title))
            popup.tag = index
            popup.target = self
            popup.action = #selector(popupChanged(_:))
            popup.widthAnchor.constraint(equalToConstant: 180).isActive = true
            row.addArrangedSubview(popup)
            popupButtons.append(popup)
            content.addArrangedSubview(row)
        }

        content.addArrangedSubview(separator())

        // Two columns keep the growing option list inside a normal window.
        let toggleColumns = NSStackView()
        toggleColumns.orientation = .horizontal
        toggleColumns.alignment = .top
        toggleColumns.spacing = 16
        let half = (toggles.count + 1) / 2
        for columnStart in [0, half] {
            let column = NSStackView()
            column.orientation = .vertical
            column.alignment = .leading
            column.spacing = 8
            let end = min(columnStart + half, toggles.count)
            if columnStart < end {
                for index in columnStart..<end {
                    let spec = toggles[index]
                    let button = NSButton(
                        checkboxWithTitle: spec.title, target: self, action: #selector(toggleChanged(_:)))
                    button.tag = index
                    toggleButtons.append(button)
                    column.addArrangedSubview(button)
                }
            }
            toggleColumns.addArrangedSubview(column)
        }
        content.addArrangedSubview(toggleColumns)

        content.addArrangedSubview(separator())

        let actions = NSStackView()
        actions.orientation = .horizontal
        actions.spacing = 8
        let openFolder = NSButton(title: "打开码表文件夹", target: self, action: #selector(openFolder))
        let reload = NSButton(title: "重新加载码表", target: self, action: #selector(reloadLexicon))
        let close = NSButton(title: "关闭", target: self, action: #selector(close))
        actions.addArrangedSubview(openFolder)
        actions.addArrangedSubview(reload)
        actions.addArrangedSubview(close)
        content.addArrangedSubview(actions)

        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 660, height: 680),
            styleMask: [.titled, .closable, .miniaturizable],
            backing: .buffered, defer: false)
        window.title = "五笔输入法设置"
        window.isReleasedWhenClosed = false
        window.contentView = content
        window.center()
        self.window = window
    }

    /// Refreshes every control from the live option values.
    private func reload() {
        ConfigEngine.apply()
        if let status = pinyinStatus {
            if LexiconStore.mixHandle != nil {
                status.stringValue = "已加载拼音词库，可用于五笔拼音混输。"
            } else {
                status.stringValue =
                    "未找到拼音词库：把 pinyin.lex（ChsPinyin.lex）或 pinyin.tsv 放到码表文件夹。"
            }
        }
        for (index, spec) in toggles.enumerated() where index < toggleButtons.count {
            let value = ConfigEngine.value(key: spec.key, fallback: 0)
            toggleButtons[index].state = value != 0 ? .on : .off
        }
        for (index, spec) in popups.enumerated() where index < popupButtons.count {
            let current = ConfigEngine.value(key: spec.key, fallback: spec.options[0].value)
            let selected = spec.options.firstIndex { $0.value == current } ?? 0
            popupButtons[index].selectItem(at: selected)
        }
    }

    @objc private func toggleChanged(_ sender: NSButton) {
        guard sender.tag >= 0 && sender.tag < toggles.count else { return }
        let spec = toggles[sender.tag]
        ConfigStore.set(spec.key, sender.state == .on ? 1 : 0)
        ConfigEngine.apply()
        reload()
    }

    @objc private func popupChanged(_ sender: NSPopUpButton) {
        let index = sender.tag
        guard index >= 0 && index < popups.count else { return }
        let spec = popups[index]
        let selected = sender.indexOfSelectedItem
        guard selected >= 0 && selected < spec.options.count else { return }
        ConfigStore.set(spec.key, spec.options[selected].value)
        ConfigEngine.apply()
        reload()
    }

    @objc private func openFolder() {
        let directory = LexiconStore.supportDirectory()
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        NSWorkspace.shared.open(directory)
    }

    @objc private func reloadLexicon() {
        LexiconStore.reload()
        ConfigEngine.setup()
        reload()
    }

    @objc private func close() {
        window?.orderOut(nil)
    }
}
