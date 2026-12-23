import Foundation

/// Process-wide code table (and optional pinyin word list) shared by every
/// input session. Loading the YAML table takes noticeable time, so it happens
/// once on first use.
enum LexiconStore {
    static let changedNotification = Notification.Name("WubiInputLexiconChanged")
    private static var lexicon: OpaquePointer?
    private static var mix: OpaquePointer?
    private static var attempted = false
    /// Old wrappers stay alive: engines may still hold an Arc clone until
    /// they swap the new table, and a stale pointer must never be freed.
    private static var retired: [OpaquePointer] = []

    static var lexiconHandle: OpaquePointer? { lexicon }
    static var mixHandle: OpaquePointer? { mix }

    /// Per-user additions merged on top of the system table.
    static func userTablePath() -> String {
        let directory = supportDirectory()
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        return directory.appendingPathComponent("user_table.yaml").path
    }

    static func supportDirectory() -> URL {
        let fm = FileManager.default
        let base =
            fm.urls(for: .applicationSupportDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSHomeDirectory()).appendingPathComponent("Library/Application Support")
        return base.appendingPathComponent("WubiInput", isDirectory: true)
    }

    private static func candidateDirectories() -> [URL] {
        var directories: [URL] = [supportDirectory()]
        if let resources = Bundle.main.resourceURL {
            directories.append(resources)
        }
        return directories
    }

    static func dictionaryPath() -> String? {
        let fm = FileManager.default
        if let env = ProcessInfo.processInfo.environment["WUBI_YAML"],
            fm.fileExists(atPath: env)
        {
            return env
        }
        for directory in candidateDirectories() {
            for name in ["wubi.yaml", "wubi.yml"] {
                let url = directory.appendingPathComponent(name)
                if fm.fileExists(atPath: url.path) {
                    return url.path
                }
            }
        }
        return nil
    }

    static func pinyinPath() -> String? {
        let fm = FileManager.default
        if let env = ProcessInfo.processInfo.environment["WUBI_PINYIN"],
            fm.fileExists(atPath: env)
        {
            return env
        }
        for directory in candidateDirectories() {
            for name in ["pinyin.lex", "pinyin.tsv", "pinyin.txt"] {
                let url = directory.appendingPathComponent(name)
                if fm.fileExists(atPath: url.path) {
                    return url.path
                }
            }
        }
        return nil
    }

    @discardableResult
    static func load() -> OpaquePointer? {
        if attempted {
            return lexicon
        }
        attempted = true
        return reload()
    }

    /// Re-reads the YAML table (and pinyin word list) and tells live
    /// controllers to swap them in.
    @discardableResult
    static func reload() -> OpaquePointer? {
        guard let path = dictionaryPath() else {
            NSLog("WubiInput: no YAML code table found in %@", supportDirectory().path)
            return lexicon
        }
        var error = [CChar](repeating: 0, count: 512)
        let started = Date()
        let loaded = path.withCString { wubi_lexicon_load($0, &error, error.count) }
        guard let loaded = loaded else {
            NSLog("WubiInput: failed to load %@: %@", path, String(cString: error))
            return lexicon
        }
        NSLog(
            "WubiInput: loaded %@ in %.0f ms",
            path, Date().timeIntervalSince(started) * 1000)
        if let old = lexicon {
            retired.append(old)
        }
        lexicon = loaded
        applyUserTable(to: loaded)
        loadMix(for: loaded)
        NotificationCenter.default.post(name: changedNotification, object: nil)
        return loaded
    }

    private static func applyUserTable(to lexicon: OpaquePointer) {
        let path = userTablePath()
        var error = [CChar](repeating: 0, count: 512)
        let applied = path.withCString {
            wubi_lexicon_set_user_table(lexicon, $0, &error, error.count)
        }
        if !applied {
            NSLog("WubiInput: user table %@ not applied: %@", path, String(cString: error))
        }
    }

    /// Cheap once-per-second check of the user-table file, called from key
    /// handling. A changed file rebuilds the pinyin reverse index and posts
    /// `changedNotification` so live engines swap the new snapshot.
    static func poll() {
        guard let lexicon = lexicon else { return }
        guard wubi_lexicon_poll_user_table(lexicon, false) else { return }
        if let mix = mix, !wubi_mix_rebuild(mix, lexicon) {
            NSLog("WubiInput: failed to rebuild pinyin reverse index for the new user table")
        }
        NSLog("WubiInput: user table changed; applying new snapshot")
        NotificationCenter.default.post(name: changedNotification, object: nil)
    }

    private static func loadMix(for lexicon: OpaquePointer) {
        if let old = mix {
            retired.append(old)
        }
        mix = nil
        guard let path = pinyinPath() else {
            NSLog("WubiInput: no pinyin word list found; mixed input stays inactive")
            return
        }
        var error = [CChar](repeating: 0, count: 512)
        let started = Date()
        let loaded = path.withCString { wubi_mix_load(lexicon, $0, &error, error.count) }
        guard let loaded = loaded else {
            NSLog("WubiInput: failed to load pinyin %@: %@", path, String(cString: error))
            return
        }
        mix = loaded
        NSLog(
            "WubiInput: loaded pinyin %@ (%d words) in %.0f ms",
            path, wubi_mix_word_count(loaded), Date().timeIntervalSince(started) * 1000)
    }

    /// Points an engine at the current code table and pinyin word list.
    /// Returns false while a composition is active (the swap is retried after
    /// the composition ends) or when no table is loaded.
    @discardableResult
    static func attach(to engine: OpaquePointer) -> Bool {
        guard let lexicon = lexicon else { return false }
        guard wubi_engine_replace_lexicon(engine, lexicon) else { return false }
        _ = wubi_engine_set_mix(engine, mix)
        return true
    }
}
