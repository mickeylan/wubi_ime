use std::ffi::{CStr, CString};
use wubi_ime_ffi::*;

fn temp_yaml() -> String {
    let path = std::env::temp_dir().join(format!(
        "wubi_ffi_test_{}_{}.yaml",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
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
