//! Settings window of the Wubi replica. Labels follow the Microsoft Wubi
//! settings page for the options the replica implements; every change is
//! saved at once to `HKCU\Software\WubiIME\Settings` and takes effect when the
//! user returns to the application they type in.

#![windows_subsystem = "windows"]

mod editor;
mod icon;
mod user_tables;

use std::cell::RefCell;
use std::ffi::c_void;
use std::path::PathBuf;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, GetDC, GetDeviceCaps, GetSysColorBrush, ReleaseDC, SetBkMode, CLEARTYPE_QUALITY,
    CLIP_DEFAULT_PRECIS, COLOR_WINDOW, DEFAULT_CHARSET, FW_BOLD, FW_NORMAL, HDC, HFONT, LOGPIXELSY,
    OUT_DEFAULT_PRECIS, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_DWORD, RRF_RT_REG_DWORD,
};
use windows::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST,
    OPENFILENAMEW,
};
use windows::Win32::UI::Controls::{BST_CHECKED, BST_UNCHECKED};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRect, CreateWindowExW, DefWindowProcW, DispatchMessageW, FindWindowW, GetDlgItem,
    GetMessageW, IsDialogMessageW, LoadCursorW, MessageBoxW, PostQuitMessage, RegisterClassExW,
    SendMessageW, SetForegroundWindow, SetProcessDPIAware, SetWindowPos, ShowWindow, UnregisterClassW,
    TranslateMessage, BM_GETCHECK, BM_SETCHECK, BN_CLICKED, BS_AUTOCHECKBOX, BS_PUSHBUTTON,
    CBN_SELCHANGE, CBS_DROPDOWNLIST, CB_ADDSTRING, CB_GETCURSEL, CB_SETCURSEL, CW_USEDEFAULT,
    HMENU, IDC_ARROW, IDOK, MB_ICONQUESTION, MB_ICONWARNING, MB_OK, MB_OKCANCEL, MSG, SWP_NOMOVE,
    SWP_NOZORDER, SW_RESTORE, SW_SHOW, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND, WM_CTLCOLORBTN,
    WM_CTLCOLORSTATIC, WM_DESTROY, WM_SETFONT, WNDCLASSEXW, WS_CAPTION, WS_CHILD, WS_MINIMIZEBOX,
    WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};
use wubi_ime_core::config::{Config, KEY, MAX_CANDIDATES_LIMIT, MIN_CANDIDATES};
use wubi_ime_core::{CandidateOrder, EnterAction};
const ID_ORDER: i32 = 117;
const ID_FIFTH: i32 = 118;
const ID_GROUP: i32 = 119;
const ID_DEDUP: i32 = 120;
const ID_ASSOCIATION: i32 = 121;
const ID_ASSOCIATION_CHAIN: i32 = 122;
const ID_ASSOCIATION_LEARN: i32 = 123;
const ID_ASSOCIATION_SINGLE: i32 = 124;
const ID_ASSOCIATION_SIZE: i32 = 125;
const ID_ASSOCIATION_CLEAR: i32 = 126;

const CLASS_NAME: PCWSTR = w!("WubiReplicaSettings");
const TITLE: &str = "牧龙五笔 设置";

const ID_DEFAULT_MODE: i32 = 101;
const ID_INPUT_MODE: i32 = 102;
const ID_AUTO_FINALIZE: i32 = 103;
const ID_ENTER: i32 = 104;
const ID_PINYIN_CAND_CODE: i32 = 105;
const ID_WUBI_CAND_PINYIN: i32 = 106;
const ID_DIGIT_PUNCT: i32 = 107;
const ID_PUNCT_KEY: i32 = 108;
const ID_SHAPE_KEY: i32 = 109;
const ID_CANDIDATES: i32 = 110;
const ID_EMOJI: i32 = 111;
const ID_RESTORE: i32 = 112;
const ID_TABLE_BACKUP: i32 = 113;
const ID_TABLE_RESTORE: i32 = 114;
const ID_TABLE_RESET: i32 = 115;
const ID_TABLE_MANAGE: i32 = 116;

/// Layout at 96 DPI.
const MARGIN: i32 = 20;
const WIDTH: i32 = 560;
const COMBO_WIDTH: i32 = 220;

/// Enter key choices in list order: Microsoft's two, then the replica's.
const ENTER_ACTIONS: [EnterAction; 3] = [
    EnterAction::CommitRaw,
    EnterAction::Clear,
    EnterAction::CommitTopCandidate,
];

thread_local! {
    static CONFIG: RefCell<Config> = RefCell::new(Config::default());
}

fn read_dword(name: &str) -> Option<u32> {
    let mut value = 0u32;
    let mut size = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(KEY),
            &HSTRING::from(name),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut c_void),
            Some(&mut size),
        )
    };
    status.is_ok().then_some(value)
}

/// Writes every option; false when any value could not be written.
fn save(config: &Config) -> bool {
    config.values().into_iter().all(|(name, value)| unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(KEY),
            &HSTRING::from(name),
            REG_DWORD.0,
            Some(&value as *const u32 as *const c_void),
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
    })
}

/// Builds the controls top to bottom, scaled for the screen DPI.
struct Layout {
    parent: HWND,
    scale: f32,
    font: HFONT,
    bold: HFONT,
    y: i32,
}

impl Layout {
    fn px(&self, value: i32) -> i32 {
        (value as f32 * self.scale).round() as i32
    }

    fn control(
        &self,
        class: PCWSTR,
        text: &str,
        style: WINDOW_STYLE,
        id: i32,
        rect: (i32, i32, i32, i32),
        bold: bool,
    ) -> HWND {
        let (x, y, width, height) = rect;
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                &HSTRING::from(text),
                WS_CHILD | WS_VISIBLE | style,
                self.px(x),
                self.px(y),
                self.px(width),
                self.px(height),
                Some(self.parent),
                Some(HMENU(id as isize as *mut c_void)),
                None,
                None,
            )
        }
        .unwrap_or_default();
        let font = if bold { self.bold } else { self.font };
        unsafe {
            SendMessageW(
                hwnd,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );
        }
        hwnd
    }

    fn header(&mut self, text: &str) {
        self.y += 10;
        self.control(
            w!("STATIC"),
            text,
            WINDOW_STYLE(0),
            0,
            (MARGIN, self.y, WIDTH - 2 * MARGIN, 24),
            true,
        );
        self.y += 30;
    }

    fn label(&mut self, text: &str) {
        self.control(
            w!("STATIC"),
            text,
            WINDOW_STYLE(0),
            0,
            (MARGIN, self.y, WIDTH - 2 * MARGIN, 20),
            false,
        );
        self.y += 22;
    }

    fn check(&mut self, id: i32, text: &str) {
        let style = WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP;
        self.control(
            w!("BUTTON"),
            text,
            style,
            id,
            (MARGIN, self.y, WIDTH - 2 * MARGIN, 24),
            false,
        );
        self.y += 30;
    }

    fn combo(&mut self, id: i32, label: &str, items: &[&str]) {
        self.control(w!("STATIC"), label, WINDOW_STYLE(0), 0,
            (MARGIN, self.y + 3, 240, 22), false);
        let style = WINDOW_STYLE(CBS_DROPDOWNLIST as u32) | WS_TABSTOP | WS_VSCROLL;
        let combo = self.control(
            w!("COMBOBOX"),
            "",
            style,
            id,
            (MARGIN + 250, self.y, COMBO_WIDTH, 240),
            false,
        );
        for item in items {
            let text = HSTRING::from(*item);
            unsafe {
                SendMessageW(
                    combo,
                    CB_ADDSTRING,
                    None,
                    Some(LPARAM(text.as_ptr() as isize)),
                );
            }
        }
        self.y += 38;
    }
}

fn item(hwnd: HWND, id: i32) -> HWND {
    unsafe { GetDlgItem(Some(hwnd), id) }.unwrap_or_default()
}

fn checked(hwnd: HWND, id: i32) -> bool {
    unsafe { SendMessageW(item(hwnd, id), BM_GETCHECK, None, None) }.0 == BST_CHECKED.0 as isize
}

fn set_checked(hwnd: HWND, id: i32, on: bool) {
    let state = if on { BST_CHECKED } else { BST_UNCHECKED };
    unsafe {
        SendMessageW(
            item(hwnd, id),
            BM_SETCHECK,
            Some(WPARAM(state.0 as usize)),
            None,
        );
    }
}

fn selection(hwnd: HWND, id: i32) -> usize {
    unsafe { SendMessageW(item(hwnd, id), CB_GETCURSEL, None, None) }
        .0
        .max(0) as usize
}

fn select(hwnd: HWND, id: i32, index: usize) {
    unsafe {
        SendMessageW(item(hwnd, id), CB_SETCURSEL, Some(WPARAM(index)), None);
    }
}

/// Microsoft shows one auto-finalize option whose value belongs to the
/// selected input mode.
fn auto_finalize(config: &Config) -> usize {
    let enabled = if config.pinyin_mix { config.auto_finalize_for_mix } else { config.auto_finalize };
    if !enabled { 2 } else { config.always_commit as usize }
}

fn show_config(hwnd: HWND, config: &Config) {
    select(hwnd, ID_DEFAULT_MODE, config.default_english as usize);
    select(hwnd, ID_INPUT_MODE, config.pinyin_mix as usize);
    select(hwnd, ID_AUTO_FINALIZE, auto_finalize(config));
    select(hwnd, ID_ORDER, config.order as usize);
    set_checked(hwnd, ID_FIFTH, config.fifth);
    set_checked(hwnd, ID_GROUP, config.group);
    set_checked(hwnd, ID_DEDUP, config.dedup);
    let enter = ENTER_ACTIONS
        .iter()
        .position(|a| *a == config.enter_action)
        .unwrap_or(2);
    select(hwnd, ID_ENTER, enter);
    set_checked(hwnd, ID_PINYIN_CAND_CODE, config.pinyin_cand_code);
    set_checked(hwnd, ID_WUBI_CAND_PINYIN, config.wubi_cand_pinyin);
    set_checked(hwnd, ID_DIGIT_PUNCT, config.digit_punct);
    set_checked(hwnd, ID_PUNCT_KEY, config.punct_key);
    set_checked(hwnd, ID_SHAPE_KEY, config.shape_key);
    select(
        hwnd,
        ID_CANDIDATES,
        (config.max_candidates - MIN_CANDIDATES) as usize,
    );
    set_checked(hwnd, ID_EMOJI, config.emoji_button);
    set_checked(hwnd, ID_ASSOCIATION, config.association);
    set_checked(hwnd, ID_ASSOCIATION_CHAIN, config.association_chain);
    set_checked(hwnd, ID_ASSOCIATION_LEARN, config.association_learn);
    set_checked(hwnd, ID_ASSOCIATION_SINGLE, config.association_single);
    select(
        hwnd,
        ID_ASSOCIATION_SIZE,
        (config.association_size - MIN_CANDIDATES) as usize,
    );
}

fn build(hwnd: HWND) -> i32 {
    let scale = unsafe {
        let hdc = GetDC(None);
        let dpi = GetDeviceCaps(Some(hdc), LOGPIXELSY);
        ReleaseDC(None, hdc);
        if dpi > 0 {
            dpi as f32 / 96.0
        } else {
            1.0
        }
    };
    let font = |weight: i32| unsafe {
        CreateFontW(
            -(15.0 * scale).round() as i32,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Microsoft YaHei UI"),
        )
    };
    let mut ui = Layout {
        parent: hwnd,
        scale,
        font: font(FW_NORMAL.0 as i32),
        bold: font(FW_BOLD.0 as i32),
        y: 6,
    };

    ui.header("常规");
    ui.combo(ID_DEFAULT_MODE, "选择输入法默认模式", &["中文", "英语"]);
    ui.combo(ID_INPUT_MODE, "选择输入模式", &["五笔输入", "五笔拼音混输"]);
    ui.combo(ID_ORDER, "候选排序", &["五笔优先", "拼音优先", "按使用频率"]);
    ui.combo(ID_AUTO_FINALIZE, "四码自动上屏", &["五笔唯一码自动上屏", "始终上屏首个五笔候选", "从不自动上屏"]);
    for (i, (id, label)) in [(ID_FIFTH, "第五码顶屏"), (ID_GROUP, "五笔拼音分组"), (ID_DEDUP, "候选去重")].into_iter().enumerate() {
        ui.control(w!("BUTTON"), label, WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
            id, (MARGIN + i as i32 * 170, ui.y, 165, 24), false);
    }
    ui.y += 30;
    ui.combo(
        ID_ENTER,
        "Enter 键",
        &["上屏五笔编码", "清除五笔编码", "上屏候选项"],
    );
    ui.check(ID_PINYIN_CAND_CODE, "显示拼音候选项的五笔编码");
    ui.check(ID_WUBI_CAND_PINYIN, "显示五笔候选项的拼音");
    ui.check(ID_DIGIT_PUNCT, "在数字字符串中输入时，自动调整句点和冒号");

    ui.header("按键");
    ui.check(ID_PUNCT_KEY, "中/英文标点切换：Ctrl + 句点");
    ui.check(ID_SHAPE_KEY, "全/半角切换：Shift + 空格");

    ui.header("外观");
    let counts: Vec<String> = (MIN_CANDIDATES..=MAX_CANDIDATES_LIMIT)
        .map(|n| n.to_string())
        .collect();
    let counts: Vec<&str> = counts.iter().map(String::as_str).collect();
    ui.combo(ID_CANDIDATES, "候选词数", &counts);
    ui.check(ID_EMOJI, "显示表情及符号面板按钮");

    ui.header("词语联想");
    for (i, (id, label)) in [
        (ID_ASSOCIATION, "启用联想"),
        (ID_ASSOCIATION_CHAIN, "连续联想"),
        (ID_ASSOCIATION_LEARN, "学习联想"),
    ]
    .into_iter()
    .enumerate()
    {
        ui.control(
            w!("BUTTON"),
            label,
            WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
            id,
            (MARGIN + i as i32 * 150, ui.y, 145, 24),
            false,
        );
    }
    ui.y += 30;
    ui.check(ID_ASSOCIATION_SINGLE, "单字上屏后也显示联想");
    ui.combo(ID_ASSOCIATION_SIZE, "联想候选数", &counts);
    ui.control(
        w!("BUTTON"),
        "清除联想学习记录…",
        WINDOW_STYLE(BS_PUSHBUTTON as u32) | WS_TABSTOP,
        ID_ASSOCIATION_CLEAR,
        (MARGIN, ui.y, 170, 30),
        false,
    );
    ui.y += 40;

    ui.header("用户码表管理");
    ui.label("用户码表：%APPDATA%\\WubiIME\\user_dict.yaml（系统码表只读）");
    let table_button = WINDOW_STYLE(BS_PUSHBUTTON as u32) | WS_TABSTOP;
    ui.control(
        w!("BUTTON"),
        "管理词条…",
        table_button,
        ID_TABLE_MANAGE,
        (MARGIN, ui.y, 110, 30),
        false,
    );
    ui.control(
        w!("BUTTON"),
        "备份码表…",
        table_button,
        ID_TABLE_BACKUP,
        (MARGIN + 120, ui.y, 105, 30),
        false,
    );
    ui.control(
        w!("BUTTON"),
        "恢复码表…",
        table_button,
        ID_TABLE_RESTORE,
        (MARGIN + 235, ui.y, 105, 30),
        false,
    );
    ui.control(
        w!("BUTTON"),
        "清空用户码表",
        table_button,
        ID_TABLE_RESET,
        (MARGIN + 350, ui.y, 130, 30),
        false,
    );
    ui.y += 44;
    ui.label("备份包含用户码表和联想学习数据；恢复前会校验并保留原文件。旧版纯码表备份仍可恢复。");

    ui.header("还原输入法默认设置");
    ui.label("这将还原为输入法的默认设置");
    ui.y += 4;
    let button = WINDOW_STYLE(BS_PUSHBUTTON as u32) | WS_TABSTOP;
    ui.control(
        w!("BUTTON"),
        "还原",
        button,
        ID_RESTORE,
        (MARGIN, ui.y, 100, 30),
        false,
    );
    ui.y += 44;
    ui.label("更改后，回到正在打字的程序即可生效。");
    ui.y += MARGIN - 10;

    CONFIG.with(|config| show_config(hwnd, &config.borrow()));
    ui.px(ui.y)
}

fn choose_yaml(hwnd: HWND, save: bool) -> Option<PathBuf> {
    let mut buffer = [0u16; 32768];
    let mut filter: Vec<u16> = "用户码表 (*.yaml)\0*.yaml\0所有文件\0*.*\0\0"
        .encode_utf16()
        .collect();
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: PCWSTR(filter.as_mut_ptr()),
        lpstrFile: windows::core::PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        lpstrDefExt: w!("yaml"),
        Flags: OFN_PATHMUSTEXIST
            | if save {
                OFN_OVERWRITEPROMPT
            } else {
                OFN_FILEMUSTEXIST
            },
        ..Default::default()
    };
    let ok = unsafe {
        if save {
            GetSaveFileNameW(&mut dialog)
        } else {
            GetOpenFileNameW(&mut dialog)
        }
    }
    .as_bool();
    if !ok {
        return None;
    }
    let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(PathBuf::from(String::from_utf16_lossy(&buffer[..len])))
}

fn table_action(hwnd: HWND, id: i32) {
    let result = (|| -> std::io::Result<String> {
        let user = user_tables::user_table_path()?;
        // Restoring must also work if the current user table is corrupt.
        let store = wubi_lex::user_table_store::UserTableStore::new(user);
        match id {
            ID_TABLE_BACKUP => {
                let Some(path) = choose_yaml(hwnd, true) else {
                    return Ok(String::new());
                };
                store.backup_to(&path)?;
                Ok(format!("用户码表和联想数据已备份到：\n{}", path.display()))
            }
            ID_TABLE_RESTORE => {
                let Some(path) = choose_yaml(hwnd, false) else {
                    return Ok(String::new());
                };
                let inspected = wubi_lex::user_table_store::ValidatedBackup::open(&path)?;
                let target = store.prepare_restore()?;
                let summary = user_tables::TableManager::summary(inspected.table());
                let answer = unsafe {
                    MessageBoxW(Some(hwnd),&HSTRING::from(format!("已通过格式与校验和校验。\n{summary}\n\n新版备份将同时恢复联想学习数据；旧版纯码表备份会保留现有联想数据。恢复前会保留当前文件，是否继续？")),&HSTRING::from("恢复用户数据"),MB_OKCANCEL|MB_ICONQUESTION)
                };
                if answer != IDOK {
                    return Ok(String::new());
                }
                let kept = store.restore(&target, &inspected)?;
                Ok(match kept {
                    Some(p) => format!("恢复成功。恢复前的用户数据已保留；原码表位于：\n{}", p.display()),
                    None => "恢复成功（此前没有用户码表；联想数据如被替换也已另行保留）。".into(),
                })
            }
            ID_TABLE_RESET => {
                let mut snapshot = store.load()?;
                let answer = unsafe {
                    MessageBoxW(
                        Some(hwnd),
                        &HSTRING::from(
                            "将清空全部用户增删和排序记录。建议先使用“备份码表”。是否继续？",
                        ),
                        &HSTRING::from("清空用户码表"),
                        MB_OKCANCEL | MB_ICONQUESTION,
                    )
                };
                if answer != IDOK {
                    return Ok(String::new());
                }
                snapshot.table = Default::default();
                store.save(&mut snapshot)?;
                Ok("用户码表已恢复为空。".into())
            }
            _ => Ok(String::new()),
        }
    })();
    match result {
        Ok(s) if !s.is_empty() => unsafe {
            MessageBoxW(Some(hwnd), &HSTRING::from(s), &HSTRING::from(TITLE), MB_OK);
        },
        Err(e) => unsafe {
            MessageBoxW(
                Some(hwnd),
                &HSTRING::from(e.to_string()),
                &HSTRING::from(TITLE),
                MB_OK | MB_ICONWARNING,
            );
        },
        _ => {}
    }
}

fn clear_association_learning(hwnd: HWND) {
    let answer = unsafe {
        MessageBoxW(
            Some(hwnd),
            &HSTRING::from("将永久清除全部联想学习记录，是否继续？"),
            &HSTRING::from("清除联想学习记录"),
            MB_OKCANCEL | MB_ICONQUESTION,
        )
    };
    if answer != IDOK {
        return;
    }
    let result = user_tables::user_table_path().and_then(|path| {
        wubi_lex::user_table_store::UserTableStore::new(path)
            .association_store()
            .clear()
    });
    let (text, flags) = match result {
        Ok(()) => ("联想学习记录已清除。".to_owned(), MB_OK),
        Err(e) => (e.to_string(), MB_OK | MB_ICONWARNING),
    };
    unsafe {
        MessageBoxW(Some(hwnd), &HSTRING::from(text), &HSTRING::from(TITLE), flags);
    }
}

fn on_command(hwnd: HWND, id: i32, code: u32) {
    if code == BN_CLICKED && id == ID_ASSOCIATION_CLEAR {
        clear_association_learning(hwnd);
        return;
    }
    if code == BN_CLICKED && id == ID_TABLE_MANAGE {
        editor::open(hwnd);
        return;
    }
    if code == BN_CLICKED && matches!(id, ID_TABLE_BACKUP | ID_TABLE_RESTORE | ID_TABLE_RESET) {
        table_action(hwnd, id);
        return;
    }
    let changed = CONFIG.with(|config| {
        let mut config = config.borrow_mut();
        let picked = code == CBN_SELCHANGE;
        let clicked = code == BN_CLICKED;
        match id {
            ID_DEFAULT_MODE if picked => config.default_english = selection(hwnd, id) == 1,
            ID_INPUT_MODE if picked => {
                config.pinyin_mix = selection(hwnd, id) == 1;
                select(hwnd, ID_AUTO_FINALIZE, auto_finalize(&config));
            }
            ID_ORDER if picked => config.order = match selection(hwnd, id) {
                1 => CandidateOrder::PinyinFirst,
                2 => CandidateOrder::Frequency,
                _ => CandidateOrder::WubiFirst,
            },
            ID_FIFTH if clicked => config.fifth = checked(hwnd, id),
            ID_GROUP if clicked => config.group = checked(hwnd, id),
            ID_DEDUP if clicked => config.dedup = checked(hwnd, id),
            ID_AUTO_FINALIZE if picked => {
                let policy = selection(hwnd, id);
                let on = policy != 2;
                if on { config.always_commit = policy == 1; }
                if config.pinyin_mix {
                    config.auto_finalize_for_mix = on;
                } else {
                    config.auto_finalize = on;
                }
            }
            ID_ENTER if picked => {
                config.enter_action =
                    ENTER_ACTIONS[selection(hwnd, id).min(ENTER_ACTIONS.len() - 1)];
            }
            ID_PINYIN_CAND_CODE if clicked => config.pinyin_cand_code = checked(hwnd, id),
            ID_WUBI_CAND_PINYIN if clicked => config.wubi_cand_pinyin = checked(hwnd, id),
            ID_DIGIT_PUNCT if clicked => config.digit_punct = checked(hwnd, id),
            ID_PUNCT_KEY if clicked => config.punct_key = checked(hwnd, id),
            ID_SHAPE_KEY if clicked => config.shape_key = checked(hwnd, id),
            ID_CANDIDATES if picked => {
                config.max_candidates =
                    (MIN_CANDIDATES + selection(hwnd, id) as u32).min(MAX_CANDIDATES_LIMIT);
            }
            ID_EMOJI if clicked => config.emoji_button = checked(hwnd, id),
            ID_ASSOCIATION if clicked => config.association = checked(hwnd, id),
            ID_ASSOCIATION_CHAIN if clicked => config.association_chain = checked(hwnd, id),
            ID_ASSOCIATION_LEARN if clicked => config.association_learn = checked(hwnd, id),
            ID_ASSOCIATION_SINGLE if clicked => config.association_single = checked(hwnd, id),
            ID_ASSOCIATION_SIZE if picked => {
                config.association_size =
                    (MIN_CANDIDATES + selection(hwnd, id) as u32).min(MAX_CANDIDATES_LIMIT);
            }
            ID_RESTORE if clicked => {
                let answer = unsafe {
                    MessageBoxW(
                        Some(hwnd),
                        &HSTRING::from("这将还原为输入法的默认设置"),
                        &HSTRING::from("还原输入法默认设置"),
                        MB_OKCANCEL | MB_ICONQUESTION,
                    )
                };
                if answer != IDOK {
                    return None;
                }
                *config = Config::default();
                show_config(hwnd, &config);
            }
            _ => return None,
        }
        Some(config.clone())
    });
    if let Some(config) = changed {
        if !save(&config) {
            unsafe {
                MessageBoxW(
                    Some(hwnd),
                    &HSTRING::from("无法保存设置。"),
                    &HSTRING::from(TITLE),
                    MB_OK | MB_ICONWARNING,
                );
            }
        }
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_COMMAND => {
            let id = (wparam.0 & 0xFFFF) as i32;
            let code = ((wparam.0 >> 16) & 0xFFFF) as u32;
            on_command(hwnd, id, code);
            LRESULT(0)
        }
        // Labels and check boxes on the window background colour.
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            SetBkMode(HDC(wparam.0 as *mut c_void), TRANSPARENT);
            LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn main() {
    unsafe {
        let _ = SetProcessDPIAware();
        // One window: a second start brings the first to the front.
        if let Ok(existing) = FindWindowW(CLASS_NAME, PCWSTR::null()) {
            if !existing.is_invalid() {
                let _ = ShowWindow(existing, SW_RESTORE);
                let _ = SetForegroundWindow(existing);
                return;
            }
        }
    }
    CONFIG.with(|config| *config.borrow_mut() = Config::from_values(read_dword));
    unsafe {
        let module = GetModuleHandleW(None).unwrap_or_default();
        let icons = icon::WindowIcons::new();
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wnd_proc),
            hInstance: HINSTANCE(module.0),
            hIcon: icons.large,
            hIconSm: icons.small,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        if RegisterClassExW(&class) == 0 {
            return;
        }
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let Ok(hwnd) = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS_NAME,
            &HSTRING::from(TITLE),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            100,
            100,
            None,
            None,
            Some(HINSTANCE(module.0)),
            None,
        ) else {
            if UnregisterClassW(CLASS_NAME, Some(HINSTANCE(module.0))).is_err() {
                // A surviving class must retain its icons until process exit.
                std::mem::forget(icons);
            }
            return;
        };
        let height = build(hwnd);
        let hdc = GetDC(None);
        let dpi = GetDeviceCaps(Some(hdc), LOGPIXELSY).max(96);
        ReleaseDC(None, hdc);
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: WIDTH * dpi / 96,
            bottom: height,
        };
        let _ = AdjustWindowRect(&mut rect, style, false);
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            rect.right - rect.left,
            rect.bottom - rect.top,
            SWP_NOMOVE | SWP_NOZORDER,
        );
        let _ = ShowWindow(hwnd, SW_SHOW);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            // Tab moves between the controls.
            if IsDialogMessageW(hwnd, &msg).as_bool() {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        // Release the class before its icons; if Windows keeps the class alive,
        // keep its handles valid until process exit rather than destroying them.
        if UnregisterClassW(CLASS_NAME, Some(HINSTANCE(module.0))).is_err() {
            std::mem::forget(icons);
        }
    }
}
