import Foundation

/// Persists the basic IME options in UserDefaults using the same option names
/// as `wubi_ime_core::config` (`MaxCandidates`, `Wubi Auto-finalize Enable`, …),
/// and applies them to a Rust engine through the FFI.
enum ConfigStore {
    static let changedNotification = Notification.Name("WubiInputConfigChanged")
    private static let defaultsKey = "config"

    /// Option names used by the menu and settings; the defaults here mirror
    /// `Config::default()` so the menu still has values before a code table is
    /// loaded.
    static let fallbackDefaults: [String: UInt32] = [
        "MaxCandidates": 5,
        "Wubi Auto-finalize Enable": 1,
        "WubiEnterKeyAction": 2,
        "PinyinMixEnable": 0,
        "WubiAutoFinalizeForMixEnable": 1,
        "Enable Wubi Intelligent Punctuation Adjustment": 1,
        "EnableFullHalfWidthSwitchKey": 0,
        "EnableChineseEnglishPunctuationSwitch": 1,
        "Default Mode": 0,
        "GroupCandidates": 1,
        "DedupCandidates": 1,
    ]

    static func stored() -> [String: UInt32] {
        let raw = UserDefaults.standard.dictionary(forKey: defaultsKey) ?? [:]
        var values: [String: UInt32] = [:]
        for (key, value) in raw {
            if let number = value as? NSNumber {
                values[key] = number.uint32Value
            }
        }
        return values
    }

    static func set(_ key: String, _ value: UInt32) {
        var values = stored()
        values[key] = value
        let encoded = values.mapValues { NSNumber(value: $0) }
        UserDefaults.standard.set(encoded, forKey: defaultsKey)
        NotificationCenter.default.post(name: changedNotification, object: nil)
    }

    static func apply(to engine: OpaquePointer) {
        for (key, value) in stored() {
            _ = key.withCString { wubi_engine_config_set(engine, $0, value) }
        }
    }

    static func value(of engine: OpaquePointer?, key: String, fallback: UInt32) -> UInt32 {
        guard let engine = engine else {
            if let storedValue = stored()[key] {
                return storedValue
            }
            return fallbackDefaults[key] ?? fallback
        }
        return key.withCString { wubi_engine_config_value(engine, $0) }
    }
}
