import Cocoa

/// Headless engine used only to read and apply the saved options when no
/// client session is active. It shares the process-wide code table.
enum ConfigEngine {
    static var engine: OpaquePointer?

    static func setup() {
        if engine == nil, let lexicon = LexiconStore.load() {
            engine = wubi_engine_new_with_lexicon(lexicon)
            if let engine = engine {
                _ = wubi_engine_set_mix(engine, LexiconStore.mixHandle)
            }
        }
        apply()
    }

    static func apply() {
        if let engine = engine {
            ConfigStore.apply(to: engine, english: false)
        }
    }

    static func value(key: String, fallback: UInt32) -> UInt32 {
        ConfigStore.value(of: engine, key: key, fallback: fallback)
    }
}

final class StatusBarController: NSObject, NSMenuDelegate {
    private let statusItem: NSStatusItem
    private let menu = NSMenu()
    private var observers: [NSObjectProtocol] = []

    override init() {
        statusItem = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        super.init()
        menu.delegate = self
        statusItem.menu = menu
        let center = NotificationCenter.default
        for name in [
            WubiInputController.stateChangedNotification,
            ConfigStore.changedNotification,
            LexiconStore.changedNotification,
        ] {
            observers.append(
                center.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
                    self?.rebuildMenu()
                    self?.updateTitle()
                })
        }
        rebuildMenu()
        updateTitle()
    }

    deinit {
        for observer in observers {
            NotificationCenter.default.removeObserver(observer)
        }
    }

    func menuNeedsUpdate(_ menu: NSMenu) {
        rebuildMenu()
        updateTitle()
    }

    private func updateTitle() {
        let chinese: Bool
        if let active = ControllerRegistry.active {
            chinese = active.isChinese
        } else {
            chinese = ConfigEngine.value(key: "Default Mode", fallback: 0) == 0
        }
        var title = chinese ? "中" : "英"
        if let active = ControllerRegistry.active, active.isFullShape {
            title += "·全"
        }
        statusItem.button?.title = title
    }

    private func rebuildMenu() {
        menu.removeAllItems()
        let active = ControllerRegistry.active
        let chinese: Bool
        if let active = active {
            chinese = active.isChinese
        } else {
            chinese = ConfigEngine.value(key: "Default Mode", fallback: 0) == 0
        }

        addItem("中/英文切换（⇧）", checked: chinese, action: #selector(toggleChinese))
        let punct = active?.isFullWidthPunct ?? true
        let punctItem = addItem("中文标点", checked: punct, action: #selector(togglePunct))
        punctItem.isEnabled = active != nil
        let shape = active?.isFullShape ?? false
        let shapeItem = addItem("全角字符", checked: shape, action: #selector(toggleShape))
        shapeItem.isEnabled = active != nil

        menu.addItem(.separator())

        let maxItem = NSMenuItem(title: "每页候选数", action: nil, keyEquivalent: "")
        let maxMenu = NSMenu()
        let currentMax = Int(ConfigEngine.value(key: "MaxCandidates", fallback: 5))
        for count in 3...9 {
            let item = NSMenuItem(
                title: "\(count)", action: #selector(setMaxCandidates(_:)), keyEquivalent: "")
            item.target = self
            item.tag = count
            item.state = count == currentMax ? .on : .off
            maxMenu.addItem(item)
        }
        maxItem.submenu = maxMenu
        menu.addItem(maxItem)

        let autoFinalize = ConfigEngine.value(key: "Wubi Auto-finalize Enable", fallback: 1) != 0
        _ = addItem(
            "四码自动上屏", checked: autoFinalize, action: #selector(toggleAutoFinalize))

        let enterItem = NSMenuItem(title: "回车键行为", action: nil, keyEquivalent: "")
        let enterMenu = NSMenu()
        let currentEnter = Int(ConfigEngine.value(key: "WubiEnterKeyAction", fallback: 2))
        for (value, title) in [(2, "上屏首选候选"), (0, "上屏原始编码"), (1, "清除编码")] {
            let item = NSMenuItem(
                title: title, action: #selector(setEnterAction(_:)), keyEquivalent: "")
            item.target = self
            item.tag = value
            item.state = value == currentEnter ? .on : .off
            enterMenu.addItem(item)
        }
        enterItem.submenu = enterMenu
        menu.addItem(enterItem)

        menu.addItem(.separator())
        addSimpleItem("设置…", action: #selector(openSettings))
        addSimpleItem("五笔字型字根表", action: #selector(openRoots))
        menu.addItem(.separator())
        addSimpleItem("重新加载码表", action: #selector(reloadLexicon))
        addSimpleItem("打开码表文件夹", action: #selector(openSupportFolder))
        addSimpleItem("退出", action: #selector(quit))

        let modeItem = menu.items.first
        modeItem?.isEnabled = true
    }

    @discardableResult
    private func addItem(_ title: String, checked: Bool, action: Selector) -> NSMenuItem {
        let item = NSMenuItem(title: title, action: action, keyEquivalent: "")
        item.target = self
        item.state = checked ? .on : .off
        menu.addItem(item)
        return item
    }

    private func addSimpleItem(_ title: String, action: Selector) {
        let item = NSMenuItem(title: title, action: action, keyEquivalent: "")
        item.target = self
        menu.addItem(item)
    }

    // MARK: - Actions

    @objc private func toggleChinese() {
        if let active = ControllerRegistry.active {
            active.toggleChineseMode()
        } else {
            let current = ConfigEngine.value(key: "Default Mode", fallback: 0)
            ConfigStore.set("Default Mode", current == 0 ? 1 : 0)
            ConfigEngine.apply()
        }
        rebuildMenu()
        updateTitle()
    }

    @objc private func togglePunct() {
        ControllerRegistry.active?.togglePunctuation()
        rebuildMenu()
        updateTitle()
    }

    @objc private func toggleShape() {
        ControllerRegistry.active?.toggleFullShape()
        rebuildMenu()
        updateTitle()
    }

    @objc private func setMaxCandidates(_ sender: NSMenuItem) {
        ConfigStore.set("MaxCandidates", UInt32(max(3, min(9, sender.tag))))
        ConfigEngine.apply()
        rebuildMenu()
    }

    @objc private func toggleAutoFinalize() {
        let current = ConfigEngine.value(key: "Wubi Auto-finalize Enable", fallback: 1)
        ConfigStore.set("Wubi Auto-finalize Enable", current == 0 ? 1 : 0)
        ConfigEngine.apply()
        rebuildMenu()
    }

    @objc private func setEnterAction(_ sender: NSMenuItem) {
        ConfigStore.set("WubiEnterKeyAction", UInt32(sender.tag))
        ConfigEngine.apply()
        rebuildMenu()
    }

    @objc private func openSettings() {
        SettingsWindowController.shared.show()
    }

    @objc private func openRoots() {
        RootsWindowController.shared.show()
    }

    @objc private func reloadLexicon() {
        LexiconStore.reload()
        ConfigEngine.setup()
        rebuildMenu()
    }

    @objc private func openSupportFolder() {
        let directory = LexiconStore.supportDirectory()
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        NSWorkspace.shared.open(directory)
    }

    @objc private func quit() {
        NSApp.terminate(nil)
    }
}
