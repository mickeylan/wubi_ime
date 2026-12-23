import Foundation

/// Persists pinyin learning counts (word -> selection count) in the support
/// folder; the Windows TSF layer keeps the same file in its data directory.
enum LearningStore {
    static var path: String {
        let directory = LexiconStore.supportDirectory()
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        return directory.appendingPathComponent("pinyin_learning.txt").path
    }

    static func load(into engine: OpaquePointer) {
        _ = path.withCString { wubi_engine_learning_load(engine, $0) }
    }

    static func save(from engine: OpaquePointer) {
        _ = path.withCString { wubi_engine_learning_save(engine, $0) }
    }
}

/// English arbitration: configures the engine with the personal English word
/// list (`english.txt`) and appends words the user picked from the English
/// candidate list.
enum EnglishStore {
    static var personalPath: String {
        let directory = LexiconStore.supportDirectory()
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        return directory.appendingPathComponent("english.txt").path
    }

    static func configure(_ engine: OpaquePointer) {
        _ = personalPath.withCString { wubi_engine_configure_english(engine, $0) }
    }

    static func saveLearning(_ engine: OpaquePointer) {
        _ = wubi_engine_save_english_learning(engine)
    }
}

/// Adjacent-word learning file used when `AssociationLearnEnable` is on.
enum AssociationStoreData {
    static var path: String {
        let directory = LexiconStore.supportDirectory()
        try? FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        return directory.appendingPathComponent("association.dat").path
    }

    static func configure(_ engine: OpaquePointer) {
        _ = path.withCString { wubi_engine_set_association_store(engine, $0) }
    }
}
