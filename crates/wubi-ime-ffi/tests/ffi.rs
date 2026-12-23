use std::ffi::{CStr, CString};
use wubi_ime_ffi::*;
use wubi_lex::user_table_store::UserTableStore;

fn temp_file(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "wubi_ffi_{}_{}_{}",
        name,
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

fn temp_yaml() -> String {
    let path = temp_file("test").with_extension("yaml");
    std::fs::write(&path, "aawt: 工作 工伤\nqwer: 测试\nww: 人\n").unwrap();
    path.to_string_lossy().into_owned()
}

unsafe fn take_string(ptr: *mut std::ffi::c_char) -> Option<String> {
    if ptr.is_null() {
        None
    } else {
        let text = CStr::from_ptr(ptr).to_str().unwrap().to_owned();
        wubi_string_free(ptr);
        Some(text)
    }
}

#[test]
fn engine_types_commits_and_reports_candidates() {
    let yaml = temp_yaml();
    let path = CString::new(yaml.as_str()).unwrap();
    let mut error = [0 as std::ffi::c_char; 256];
    unsafe {
        let engine = wubi_engine_new(path.as_ptr(), error.as_mut_ptr(), error.len());
        assert!(!engine.is_null());
        assert_eq!(wubi_engine_type_letter(engine, b'a' as _) & WUBI_OUTCOME_CONSUMED, 1);
        assert!(wubi_engine_is_composing(engine));
        assert_eq!(take_string(wubi_engine_marked_text(engine)).as_deref(), Some("a"));
        assert!(wubi_engine_candidate_count(engine) > 0);
        assert_eq!(take_string(wubi_engine_candidate_word(engine, 0)).as_deref(), Some("工作"));

        // Typing the fourth letter of a unique code auto-finalizes.
        wubi_engine_escape(engine);
        wubi_engine_type_letter(engine, b'q' as _);
        wubi_engine_type_letter(engine, b'w' as _);
        wubi_engine_type_letter(engine, b'e' as _);
        let outcome = wubi_engine_type_letter(engine, b'r' as _);
        assert_eq!(outcome & WUBI_OUTCOME_CONSUMED, 1);
        assert_eq!(take_string(wubi_engine_take_commit(engine)).as_deref(), Some("测试"));
        assert!(!wubi_engine_is_composing(engine));
        wubi_engine_free(engine);
    }
    let _ = std::fs::remove_file(yaml);
}

#[test]
fn missing_yaml_reports_error() {
    let path = CString::new("/nonexistent/wubi.yaml").unwrap();
    let mut error = [0 as std::ffi::c_char; 256];
    unsafe {
        let engine = wubi_engine_new(path.as_ptr(), error.as_mut_ptr(), error.len());
        assert!(engine.is_null());
        let message = CStr::from_ptr(error.as_ptr()).to_str().unwrap();
        assert!(message.contains("/nonexistent/wubi.yaml"), "{message}");
    }
}

#[test]
fn punctuation_modes_and_shape_follow_the_tsf_rules() {
    let yaml = temp_yaml();
    let path = CString::new(yaml.as_str()).unwrap();
    let mut error = [0 as std::ffi::c_char; 256];
    unsafe {
        let engine = wubi_engine_new(path.as_ptr(), error.as_mut_ptr(), error.len());
        assert!(!engine.is_null());
        // Full-width comma in Chinese mode.
        let outcome = wubi_engine_handle_char(engine, ',' as u32);
        assert_eq!(outcome & WUBI_OUTCOME_CONSUMED, 1);
        assert_eq!(take_string(wubi_engine_take_commit(engine)).as_deref(), Some("，"));
        // Digit then '.' stays ASCII (digit_punct default on).
        assert_eq!(wubi_engine_handle_char(engine, '3' as u32), 0);
        assert_eq!(wubi_engine_handle_char(engine, '.' as u32), 0);
        // Full shape converts a digit.
        assert!(wubi_engine_toggle_shape(engine));
        let outcome = wubi_engine_handle_char(engine, '7' as u32);
        assert_eq!(outcome & WUBI_OUTCOME_CONSUMED, 1);
        assert_eq!(take_string(wubi_engine_take_commit(engine)).as_deref(), Some("７"));
        assert!(!wubi_engine_toggle_shape(engine));
        // Full-width punctuation can be turned off.
        assert!(!wubi_engine_toggle_punct(engine));
        assert_eq!(wubi_engine_handle_char(engine, ',' as u32), 0);
        assert!(wubi_engine_toggle_punct(engine));
        // Shift tap switches to English; letters then pass through.
        assert!(wubi_engine_is_chinese(engine));
        wubi_engine_shift_tap(engine, false);
        assert!(!wubi_engine_is_chinese(engine));
        assert_eq!(wubi_engine_handle_char(engine, 'a' as u32), 0);
        wubi_engine_free(engine);
    }
    let _ = std::fs::remove_file(yaml);
}

#[test]
fn config_values_apply_to_the_session() {
    let yaml = temp_yaml();
    let path = CString::new(yaml.as_str()).unwrap();
    let mut error = [0 as std::ffi::c_char; 256];
    unsafe {
        let engine = wubi_engine_new(path.as_ptr(), error.as_mut_ptr(), error.len());
        assert!(!engine.is_null());
        let key = CString::new("MaxCandidates").unwrap();
        assert_eq!(wubi_engine_config_value(engine, key.as_ptr()), 5);
        assert!(wubi_engine_config_set(engine, key.as_ptr(), 3));
        assert_eq!(wubi_engine_config_value(engine, key.as_ptr()), 3);
        let unknown = CString::new("NotAKey").unwrap();
        assert!(!wubi_engine_config_set(engine, unknown.as_ptr(), 1));
        wubi_engine_type_letter(engine, b'w' as _);
        wubi_engine_type_letter(engine, b'w' as _);
        assert!(wubi_engine_candidate_count(engine) <= 3);
        wubi_engine_free(engine);
    }
    let _ = std::fs::remove_file(yaml);
}

#[test]
fn pinyin_mix_lists_pinyin_candidates_and_hints() {
    let yaml = temp_yaml();
    let pinyin = std::env::temp_dir().join(format!(
        "wubi_ffi_pinyin_{}_{}.tsv",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::write(&pinyin, "# comment\ngongzuo\t工作\nzg\t中国\n").unwrap();
    let yaml_c = CString::new(yaml.as_str()).unwrap();
    let pinyin_c = CString::new(pinyin.to_string_lossy().as_ref()).unwrap();
    let mut error = [0 as std::ffi::c_char; 256];
    unsafe {
        let lexicon = wubi_lexicon_load(yaml_c.as_ptr(), error.as_mut_ptr(), error.len());
        assert!(!lexicon.is_null());
        let mix = wubi_mix_load(lexicon, pinyin_c.as_ptr(), error.as_mut_ptr(), error.len());
        assert!(!mix.is_null());
        assert_eq!(wubi_mix_word_count(mix), 2);
        let engine = wubi_engine_new_with_lexicon(lexicon);
        assert!(wubi_engine_set_mix(engine, mix));

        // Default (PinyinMixEnable = 1) recalls the pinyin word.
        for ch in "gongzuo".chars() {
            wubi_engine_handle_char(engine, ch as u32);
        }
        assert!(wubi_engine_is_composing(engine));
        let count = wubi_engine_candidate_count(engine);
        assert!(count > 0);
        let mut found = false;
        for index in 0..count {
            if take_string(wubi_engine_candidate_word(engine, index)).as_deref() == Some("工作") {
                found = true;
                assert_eq!(
                    take_string(wubi_engine_candidate_hint(engine, index)).as_deref(),
                    Some("aawt")
                );
            }
        }
        assert!(found, "pinyin candidate 工作 missing");
        wubi_engine_escape(engine);

        // Turning the option off removes pinyin candidates.
        let key = CString::new("PinyinMixEnable").unwrap();
        assert!(wubi_engine_config_set(engine, key.as_ptr(), 0));
        wubi_engine_handle_char(engine, 'z' as u32);
        assert_eq!(wubi_engine_candidate_count(engine), 0);

        wubi_engine_free(engine);
        wubi_mix_free(mix);
        wubi_lexicon_free(lexicon);
    }
    let _ = std::fs::remove_file(yaml);
    let _ = std::fs::remove_file(pinyin);
}

#[test]
fn pinyin_learning_persists_and_reorders_candidates() {
    let yaml = temp_yaml();
    let pinyin = temp_file("pinyin_learning.tsv");
    std::fs::write(&pinyin, "gongzuo\t工作\ngongzuo\t公共\n").unwrap();
    let learning = temp_file("learning.txt");
    let yaml_c = CString::new(yaml.as_str()).unwrap();
    let pinyin_c = CString::new(pinyin.to_string_lossy().as_ref()).unwrap();
    let learning_c = CString::new(learning.to_string_lossy().as_ref()).unwrap();
    let mut error = [0 as std::ffi::c_char; 256];
    unsafe {
        let lexicon = wubi_lexicon_load(yaml_c.as_ptr(), error.as_mut_ptr(), error.len());
        assert!(!lexicon.is_null());
        let mix = wubi_mix_load(lexicon, pinyin_c.as_ptr(), error.as_mut_ptr(), error.len());
        assert!(!mix.is_null());
        let engine = wubi_engine_new_with_lexicon(lexicon);
        assert!(wubi_engine_set_mix(engine, mix));
        for ch in "gongzuo".chars() {
            wubi_engine_handle_char(engine, ch as u32);
        }
        let count = wubi_engine_candidate_count(engine);
        let mut target = None;
        for index in 0..count {
            if take_string(wubi_engine_candidate_word(engine, index)).as_deref() == Some("公共") {
                target = Some(index);
            }
        }
        let target = target.expect("pinyin candidate 公共 missing");
        wubi_engine_select_candidate(engine, target);
        assert!(wubi_engine_is_composing(engine), "pinyin pick must stage");
        wubi_engine_space(engine);
        assert_eq!(
            take_string(wubi_engine_take_commit(engine)).as_deref(),
            Some("公共")
        );
        assert!(wubi_engine_learning_save(engine, learning_c.as_ptr()));
        let saved = std::fs::read_to_string(&learning).unwrap();
        assert!(saved.contains("公共\t1"), "{saved}");
        wubi_engine_free(engine);
        wubi_mix_free(mix);
        wubi_lexicon_free(lexicon);

        let lexicon = wubi_lexicon_load(yaml_c.as_ptr(), error.as_mut_ptr(), error.len());
        let mix = wubi_mix_load(lexicon, pinyin_c.as_ptr(), error.as_mut_ptr(), error.len());
        let engine = wubi_engine_new_with_lexicon(lexicon);
        assert!(wubi_engine_set_mix(engine, mix));
        assert!(wubi_engine_learning_load(engine, learning_c.as_ptr()));
        for ch in "gongzuo".chars() {
            wubi_engine_handle_char(engine, ch as u32);
        }
        assert_eq!(
            take_string(wubi_engine_candidate_word(engine, 0)).as_deref(),
            Some("公共")
        );
        wubi_engine_free(engine);
        wubi_mix_free(mix);
        wubi_lexicon_free(lexicon);
    }
    let _ = std::fs::remove_file(yaml);
    let _ = std::fs::remove_file(pinyin);
    let _ = std::fs::remove_file(learning);
}

#[test]
fn user_table_overlay_applies_and_polls() {
    let yaml = temp_yaml();
    let table_path = temp_file("user_table.yaml");
    let store = UserTableStore::new(table_path.clone());
    let mut snapshot = store.load().unwrap();
    snapshot.table.add("aawt", "用户词").unwrap();
    store.save(&mut snapshot).unwrap();
    let yaml_c = CString::new(yaml.as_str()).unwrap();
    let table_c = CString::new(table_path.to_string_lossy().as_ref()).unwrap();
    let mut error = [0 as std::ffi::c_char; 256];
    unsafe {
        let lexicon = wubi_lexicon_load(yaml_c.as_ptr(), error.as_mut_ptr(), error.len());
        assert!(!lexicon.is_null());
        assert!(wubi_lexicon_set_user_table(
            lexicon,
            table_c.as_ptr(),
            error.as_mut_ptr(),
            error.len()
        ));
        let engine = wubi_engine_new_with_lexicon(lexicon);
        for ch in "aawt".chars() {
            wubi_engine_handle_char(engine, ch as u32);
        }
        let count = wubi_engine_candidate_count(engine);
        let mut words = Vec::new();
        for index in 0..count {
            words.push(take_string(wubi_engine_candidate_word(engine, index)).unwrap());
        }
        assert!(words.contains(&"用户词".to_string()), "{words:?}");
        wubi_engine_escape(engine);

        // Rewriting the file and forcing a poll reports the change.
        let mut snapshot = store.load().unwrap();
        snapshot.table.add("aawt", "第二词").unwrap();
        store.save(&mut snapshot).unwrap();
        assert!(wubi_lexicon_poll_user_table(lexicon, true));
        assert!(wubi_engine_replace_lexicon(engine, lexicon));
        for ch in "aawt".chars() {
            wubi_engine_handle_char(engine, ch as u32);
        }
        let count = wubi_engine_candidate_count(engine);
        let mut words = Vec::new();
        for index in 0..count {
            words.push(take_string(wubi_engine_candidate_word(engine, index)).unwrap());
        }
        assert!(words.contains(&"第二词".to_string()), "{words:?}");
        assert!(words.contains(&"用户词".to_string()), "{words:?}");
        wubi_engine_free(engine);
        wubi_lexicon_free(lexicon);
    }
    let _ = std::fs::remove_file(yaml);
    let _ = std::fs::remove_file(table_path);
}

#[test]
fn association_lists_follow_up_words_after_commit() {
    let yaml = temp_file("association").with_extension("yaml");
    std::fs::write(&yaml, "aawt: 工作\nbbbb: 工作台\n").unwrap();
    let yaml_c = CString::new(yaml.to_string_lossy().as_ref()).unwrap();
    let mut error = [0 as std::ffi::c_char; 256];
    unsafe {
        let lexicon = wubi_lexicon_load(yaml_c.as_ptr(), error.as_mut_ptr(), error.len());
        assert!(!lexicon.is_null());
        let engine = wubi_engine_new_with_lexicon(lexicon);
        // The index is built in a worker thread; retry commits until it lands.
        for _ in 0..100 {
            for ch in "aawt".chars() {
                wubi_engine_handle_char(engine, ch as u32);
            }
            assert_eq!(
                take_string(wubi_engine_take_commit(engine)).as_deref(),
                Some("工作")
            );
            if wubi_engine_has_association(engine) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(wubi_engine_has_association(engine), "association never appeared");
        assert_eq!(wubi_engine_association_count(engine), 1);
        assert_eq!(
            take_string(wubi_engine_association_word(engine, 0)).as_deref(),
            Some("台")
        );
        let outcome = wubi_engine_association_select(engine, 0);
        assert_eq!(outcome & WUBI_OUTCOME_CONSUMED, 1);
        assert_eq!(
            take_string(wubi_engine_take_commit(engine)).as_deref(),
            Some("台")
        );
        wubi_engine_free(engine);
        wubi_lexicon_free(lexicon);
    }
    let _ = std::fs::remove_file(yaml);
}

#[test]
fn association_includes_pinyin_words_after_pinyin_commit() {
    let yaml = temp_yaml();
    let pinyin = temp_file("pinyin_association.tsv");
    std::fs::write(&pinyin, "gongzuo\t工作\ngongzuoshi\t工作室\n").unwrap();
    let yaml_c = CString::new(yaml.as_str()).unwrap();
    let pinyin_c = CString::new(pinyin.to_string_lossy().as_ref()).unwrap();
    let mut error = [0 as std::ffi::c_char; 256];
    unsafe {
        let lexicon = wubi_lexicon_load(yaml_c.as_ptr(), error.as_mut_ptr(), error.len());
        assert!(!lexicon.is_null());
        let mix = wubi_mix_load(lexicon, pinyin_c.as_ptr(), error.as_mut_ptr(), error.len());
        assert!(!mix.is_null());
        let engine = wubi_engine_new_with_lexicon(lexicon);
        assert!(wubi_engine_set_mix(engine, mix));
        // 工作室 exists only in the pinyin word list, not in the YAML table.
        for _ in 0..100 {
            for ch in "gongzuo".chars() {
                wubi_engine_handle_char(engine, ch as u32);
            }
            let count = wubi_engine_candidate_count(engine);
            let mut target = None;
            for index in 0..count {
                if take_string(wubi_engine_candidate_word(engine, index)).as_deref() == Some("工作") {
                    target = Some(index);
                }
            }
            let target = target.expect("pinyin candidate 工作 missing");
            wubi_engine_select_candidate(engine, target);
            wubi_engine_space(engine);
            assert_eq!(
                take_string(wubi_engine_take_commit(engine)).as_deref(),
                Some("工作")
            );
            if wubi_engine_has_association(engine) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            wubi_engine_has_association(engine),
            "pinyin association never appeared"
        );
        let count = wubi_engine_association_count(engine);
        let mut items = Vec::new();
        for index in 0..count {
            items.push(take_string(wubi_engine_association_word(engine, index)).unwrap());
        }
        let target = items
            .iter()
            .position(|item| item == "室")
            .unwrap_or_else(|| panic!("pinyin association 室 missing: {items:?}"));
        let outcome = wubi_engine_association_select(engine, target);
        assert_eq!(outcome & WUBI_OUTCOME_CONSUMED, 1);
        assert_eq!(
            take_string(wubi_engine_take_commit(engine)).as_deref(),
            Some("室")
        );
        wubi_engine_free(engine);
        wubi_mix_free(mix);
        wubi_lexicon_free(lexicon);
    }
    let _ = std::fs::remove_file(yaml);
    let _ = std::fs::remove_file(pinyin);
}

#[test]
fn page_accessors_and_engine_commit() {
    let yaml = temp_file("pages").with_extension("yaml");
    std::fs::write(&yaml, "aa: 甲 乙 丙 丁 戊\n").unwrap();
    let yaml_c = CString::new(yaml.to_string_lossy().as_ref()).unwrap();
    let mut error = [0 as std::ffi::c_char; 256];
    unsafe {
        let engine = wubi_engine_new(yaml_c.as_ptr(), error.as_mut_ptr(), error.len());
        assert!(!engine.is_null());
        let key = CString::new("MaxCandidates").unwrap();
        assert!(wubi_engine_config_set(engine, key.as_ptr(), 3));
        wubi_engine_handle_char(engine, 'a' as u32);
        wubi_engine_handle_char(engine, 'a' as u32);
        assert_eq!(wubi_engine_candidate_count(engine), 3);
        assert_eq!(wubi_engine_page_index(engine), 0);
        assert_eq!(wubi_engine_page_count(engine), 2);
        assert!(wubi_engine_has_multiple_pages(engine));
        assert!(!wubi_engine_candidate_group_start(engine, 0));
        assert_ne!(wubi_engine_page(engine, 1) & WUBI_OUTCOME_CHANGED, 0);
        assert_eq!(wubi_engine_page_index(engine), 1);
        assert_eq!(wubi_engine_candidate_count(engine), 2);
        assert_eq!(
            take_string(wubi_engine_commit(engine)).as_deref(),
            Some("丁")
        );
        assert!(!wubi_engine_is_composing(engine));
        assert_eq!(wubi_engine_page_count(engine), 0);
        wubi_engine_free(engine);
    }
    let _ = std::fs::remove_file(yaml);
}

#[test]
fn english_arbitration_configures_and_saves_personal_words() {
    let yaml = temp_yaml();
    let english = temp_file("english_words.txt");
    let yaml_c = CString::new(yaml.as_str()).unwrap();
    let english_c = CString::new(english.to_string_lossy().as_ref()).unwrap();
    let mut error = [0 as std::ffi::c_char; 256];
    unsafe {
        let engine = wubi_engine_new(yaml_c.as_ptr(), error.as_mut_ptr(), error.len());
        assert!(!engine.is_null());
        let learn = CString::new("EnglishLearnEnable").unwrap();
        assert!(wubi_engine_config_set(engine, learn.as_ptr(), 1));
        assert!(wubi_engine_configure_english(engine, english_c.as_ptr()));
        for ch in "compu".chars() {
            wubi_engine_handle_char(engine, ch as u32);
        }
        assert!(wubi_engine_is_composing(engine));
        let count = wubi_engine_candidate_count(engine);
        let mut words = Vec::new();
        for index in 0..count {
            words.push(take_string(wubi_engine_candidate_word(engine, index)).unwrap());
        }
        assert_eq!(words[0], "compu");
        assert!(words.contains(&"computer".to_string()), "{words:?}");
        // Space commits the typed prefix rather than auto-completing it.
        wubi_engine_space(engine);
        assert_eq!(
            take_string(wubi_engine_take_commit(engine)).as_deref(),
            Some("compu")
        );
        // Picking a completion commits the word and records English learning.
        for ch in "compu".chars() {
            wubi_engine_handle_char(engine, ch as u32);
        }
        let count = wubi_engine_candidate_count(engine);
        let mut computer = None;
        for index in 0..count {
            if take_string(wubi_engine_candidate_word(engine, index)).as_deref() == Some("computer") {
                computer = Some(index);
            }
        }
        let computer = computer.expect("completion computer missing");
        wubi_engine_select_candidate(engine, computer);
        assert_eq!(
            take_string(wubi_engine_take_commit(engine)).as_deref(),
            Some("computer")
        );
        assert!(wubi_engine_save_english_learning(engine));
        let saved = std::fs::read_to_string(&english).unwrap();
        assert!(saved.contains("computer"), "{saved}");
        wubi_engine_free(engine);
    }
    let _ = std::fs::remove_file(yaml);
    let _ = std::fs::remove_file(english);
}
