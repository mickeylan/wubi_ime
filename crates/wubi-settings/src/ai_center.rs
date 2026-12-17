//! Text shown by the AI management center for the service's real cache.
//!
//! These functions are pure: they never call the service or read a file, so
//! the status wording, the process-wide VRAM caveat and the disabled operations
//! for image purposes can be tested without starting a model.

use wubi_ai_proto::{
    ErrorCode, ManageAction, MemoryBasis, ModelState, Purpose, StatusNote, StatusSnapshot,
};

use crate::model_center::human_size;

pub fn role_name(purpose: Purpose) -> &'static str {
    match purpose {
        Purpose::Translation => "翻译",
        Purpose::General => "通用指令",
        Purpose::Ocr => "OCR 识字",
        Purpose::Vision => "视觉理解",
    }
}

pub fn action_name(action: ManageAction) -> &'static str {
    match action {
        ManageAction::Load => "加载",
        ManageAction::Unload => "卸载",
        ManageAction::Test => "样例测试",
    }
}

pub fn error_text(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::NoModel => "未配置或找不到模型",
        ErrorCode::Busy => "服务正忙",
        ErrorCode::TooLong => "内容过长",
        ErrorCode::Failed => "执行失败",
        ErrorCode::BadRequest => "请求无效",
        ErrorCode::Loading => "模型仍在加载",
        ErrorCode::Unsupported => "当前服务不支持该用途",
    }
}

fn state_text(snapshot: &StatusSnapshot) -> String {
    if snapshot.note == StatusNote::AiDisabled {
        return "AI 已关闭".to_owned();
    }
    if snapshot.note == StatusNote::ImageInScreenshotProcess {
        // The image caches belong to the screenshot worker. This is a fact,
        // not a failed load, so it must never be shown as an error.
        return "由截图进程按需加载".to_owned();
    }
    if snapshot.note == StatusNote::ScreenshotWorkerNotRunning {
        return "未加载（截图进程未运行）".to_owned();
    }
    let state = match snapshot.state {
        ModelState::NotLoaded if snapshot.note == StatusNote::NoModelConfigured => {
            "未加载（未配置模型）"
        }
        ModelState::NotLoaded => "未加载",
        ModelState::Loading => "加载中",
        ModelState::Ready => "已就绪",
        ModelState::Running => "推理中",
        ModelState::Unloading => "卸载中",
        ModelState::Failed => "失败",
    };
    let suffix = if snapshot.note == StatusNote::ScreenshotWorkerBusy {
        "（截图进程正忙）"
    } else {
        ""
    };
    match snapshot.error {
        Some(code)
            if snapshot.state == ModelState::Failed
                || snapshot.note != StatusNote::NoModelConfigured =>
        {
            format!("{state}（{}）{suffix}", error_text(code))
        }
        _ => format!("{state}{suffix}"),
    }
}

/// One line per purpose: state, the loaded file's name and size, then any
/// explicit error. A full path is never received from the service.
pub fn status_text(snapshot: &StatusSnapshot) -> String {
    let mut text = format!("{}：{}", role_name(snapshot.purpose), state_text(snapshot));
    if let Some(model) = &snapshot.model {
        text.push_str(" · ");
        text.push_str(model);
        if let Some(bytes) = snapshot.model_bytes {
            text.push_str(&format!("（{}）", human_size(bytes)));
        }
    }
    match snapshot.note {
        StatusNote::ImageInScreenshotProcess => text.push_str("；本服务不托管该缓存"),
        StatusNote::ScreenshotWorkerNotRunning => {
            text.push_str("；加载或样例测试会启动该进程，查询状态不会")
        }
        StatusNote::ScreenshotWorkerBusy => text.push_str("；暂不读取缓存，避免阻塞截图"),
        _ => {}
    }
    text
}

/// The process-wide VRAM reading. It is deliberately not presented as one
/// model's own usage; an unavailable counter stays unknown instead of zero.
pub fn memory_text(snapshots: &[StatusSnapshot; 4]) -> String {
    let Some(snapshot) = snapshots
        .iter()
        .find(|snapshot| snapshot.memory_basis == MemoryBasis::ProcessLocal)
    else {
        return "本进程显存：不可测（DXGI 不可用），不显示为 0。".to_owned();
    };
    let Some(used) = snapshot.process_vram else {
        return "本进程显存：不可测（DXGI 不可用），不显示为 0。".to_owned();
    };
    let total = snapshot
        .adapter_total
        .map_or_else(|| "适配器总显存未知".to_owned(), |total| {
            format!("适配器 {}", human_size(total))
        });
    format!(
        "本进程显存：{} / {}（进程级口径，非单模型占用）",
        human_size(used),
        total
    )
}

/// Whether a manual operation may run for this snapshot. A legacy snapshot that
/// says the service does not host image caches stays disabled. The new notes
/// distinguish a definitively absent cache (load/test may start the worker)
/// from a busy screenshot (no operation may queue behind it).
pub fn action_enabled(snapshot: &StatusSnapshot, action: ManageAction) -> bool {
    if matches!(
        snapshot.note,
        StatusNote::ImageInScreenshotProcess
            | StatusNote::AiDisabled
            | StatusNote::ScreenshotWorkerBusy
    ) {
        return false;
    }
    if matches!(
        snapshot.state,
        ModelState::Loading | ModelState::Running | ModelState::Unloading
    ) {
        return false;
    }
    match action {
        ManageAction::Load | ManageAction::Test => true,
        ManageAction::Unload => snapshot.state != ModelState::NotLoaded,
    }
}

fn elapsed_text(elapsed_ms: u32) -> String {
    if elapsed_ms < 1_000 {
        format!("{elapsed_ms} 毫秒")
    } else {
        format!("{:.1} 秒", elapsed_ms as f64 / 1_000.0)
    }
}

/// Result line after a manual load, unload or synthetic test.
pub fn manage_text(
    purpose: Purpose,
    action: ManageAction,
    state: ModelState,
    error: Option<ErrorCode>,
    elapsed_ms: u32,
) -> String {
    let role = role_name(purpose);
    let is_test = action == ManageAction::Test;
    let action = action_name(action);
    let elapsed = elapsed_text(elapsed_ms);
    match error {
        Some(ErrorCode::Unsupported) => format!(
            "{role} {action}：当前服务不托管该用途（图像模型在截图进程），未执行。耗时 {elapsed}。"
        ),
        Some(code) => {
            // A failed fixed bilingual sample may be a template mismatch rather
            // than a broken model, so name the actionable next step.
            let hint = if is_test
                && purpose == Purpose::Translation
                && matches!(code, ErrorCode::Failed)
            {
                "（固定双向样例失败；若为其他 Hy-MT 版本，请检测元数据并恢复默认模板）"
            } else {
                ""
            };
            format!(
                "{role} {action}失败：{}{hint}。耗时 {elapsed}。",
                error_text(code)
            )
        }
        None if state == ModelState::Failed => {
            format!("{role} {action}失败：模型未就绪。耗时 {elapsed}。")
        }
        None => {
            let state = match state {
                ModelState::NotLoaded => "未加载",
                ModelState::Loading => "加载中",
                ModelState::Ready => "已就绪",
                ModelState::Running => "推理中",
                ModelState::Unloading => "卸载中",
                ModelState::Failed => "失败",
            };
            // A synthetic sample proves the load and one inference call ran; it
            // does not prove the output is correct or that the projector is a
            // compatibility match, so it must not read as an unqualified pass.
            let caveat = match (is_test, purpose) {
                (true, Purpose::Translation) => {
                    "（固定中英双向样例，仅检查非空与输出语种，未校验翻译质量或模板完全一致）"
                }
                (true, _) => {
                    "（合成样例，仅验证加载与一次推理可执行，未校验输出内容或投影匹配）"
                }
                (false, _) => "",
            };
            format!("{role} {action}完成：{state}{caveat}。耗时 {elapsed}。")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(purpose: Purpose) -> StatusSnapshot {
        StatusSnapshot {
            purpose,
            state: ModelState::NotLoaded,
            note: StatusNote::None,
            error: None,
            memory_basis: MemoryBasis::Unavailable,
            model: None,
            model_bytes: None,
            process_vram: None,
            adapter_total: None,
        }
    }

    #[test]
    fn four_purposes_are_named_in_chinese_with_the_real_state() {
        let mut ready = snapshot(Purpose::Translation);
        ready.state = ModelState::Ready;
        ready.model = Some("hy-mt.gguf".into());
        ready.model_bytes = Some(2 << 30);
        let text = status_text(&ready);
        assert!(text.starts_with("翻译：已就绪"));
        assert!(text.contains("hy-mt.gguf"));
        assert!(text.contains("2.0 GiB"));

        let mut missing = snapshot(Purpose::General);
        missing.state = ModelState::Failed;
        missing.note = StatusNote::NoModelConfigured;
        missing.error = Some(ErrorCode::NoModel);
        let text = status_text(&missing);
        assert!(text.contains("通用指令"));
        assert!(text.contains("未配置"));
        assert!(text.contains("未配置或找不到模型"));
    }

    #[test]
    fn image_purposes_are_not_false_errors_and_their_actions_are_disabled() {
        for purpose in [Purpose::Ocr, Purpose::Vision] {
            let mut image = snapshot(purpose);
            image.note = StatusNote::ImageInScreenshotProcess;
            let text = status_text(&image);
            assert!(text.contains("由截图进程按需加载"));
            assert!(text.contains("本服务不托管"));
            assert!(!text.contains("失败"));
            for action in [
                ManageAction::Load,
                ManageAction::Unload,
                ManageAction::Test,
            ] {
                assert!(!action_enabled(&image, action));
            }
        }
        // Once a later service version reports the cache as its own, the same
        // snapshot shape enables the operations.
        let mut hosted = snapshot(Purpose::Vision);
        hosted.state = ModelState::Ready;
        assert!(action_enabled(&hosted, ManageAction::Load));
        assert!(action_enabled(&hosted, ManageAction::Test));
        assert!(action_enabled(&hosted, ManageAction::Unload));
    }

    #[test]
    fn screenshot_worker_states_are_explicit_and_never_block_the_ui() {
        for purpose in [Purpose::Ocr, Purpose::Vision] {
            let mut stopped = snapshot(purpose);
            stopped.note = StatusNote::ScreenshotWorkerNotRunning;
            let text = status_text(&stopped);
            assert!(text.contains("截图进程未运行"));
            assert!(text.contains("加载或样例测试会启动该进程"));
            assert!(action_enabled(&stopped, ManageAction::Load));
            assert!(action_enabled(&stopped, ManageAction::Test));
            assert!(!action_enabled(&stopped, ManageAction::Unload));

            let mut busy = snapshot(purpose);
            busy.note = StatusNote::ScreenshotWorkerBusy;
            busy.state = ModelState::Ready;
            busy.model = Some("image.gguf".into());
            let text = status_text(&busy);
            assert!(text.contains("截图进程正忙"));
            assert!(text.contains("避免阻塞截图"));
            for action in [
                ManageAction::Load,
                ManageAction::Unload,
                ManageAction::Test,
            ] {
                assert!(!action_enabled(&busy, action));
            }
        }
    }

    #[test]
    fn transient_states_and_an_absent_cache_disable_what_cannot_help() {
        let mut loading = snapshot(Purpose::Translation);
        loading.state = ModelState::Loading;
        for action in [
            ManageAction::Load,
            ManageAction::Unload,
            ManageAction::Test,
        ] {
            assert!(!action_enabled(&loading, action));
        }
        let idle = snapshot(Purpose::Translation);
        assert!(action_enabled(&idle, ManageAction::Load));
        assert!(action_enabled(&idle, ManageAction::Test));
        assert!(!action_enabled(&idle, ManageAction::Unload));
    }

    #[test]
    fn process_memory_is_labelled_as_process_wide_and_never_zero() {
        let unknown: [StatusSnapshot; 4] =
            std::array::from_fn(|index| snapshot(Purpose::ALL[index]));
        let text = memory_text(&unknown);
        assert!(text.contains("不可测"));
        assert!(text.contains("不显示为 0"));
        assert!(!text.contains("0 B"));

        let mut usage: [StatusSnapshot; 4] =
            std::array::from_fn(|index| snapshot(Purpose::ALL[index]));
        for entry in &mut usage {
            entry.memory_basis = MemoryBasis::ProcessLocal;
            entry.process_vram = Some(512 << 20);
            entry.adapter_total = Some(12 << 30);
        }
        let text = memory_text(&usage);
        assert!(text.contains("512.0 MiB"));
        assert!(text.contains("12.0 GiB"));
        assert!(text.contains("进程级口径"));
        assert!(text.contains("非单模型占用"));
    }

    #[test]
    fn manual_results_show_elapsed_time_and_errors() {
        let done = manage_text(
            Purpose::Translation,
            ManageAction::Load,
            ModelState::Ready,
            None,
            1_250,
        );
        assert!(done.contains("翻译 加载完成"));
        assert!(done.contains("已就绪"));
        assert!(done.contains("1.2 秒"));

        let unsupported = manage_text(
            Purpose::Ocr,
            ManageAction::Load,
            ModelState::NotLoaded,
            Some(ErrorCode::Unsupported),
            0,
        );
        assert!(unsupported.contains("不托管"));
        assert!(unsupported.contains("未执行"));
        assert!(!unsupported.contains("失败"));

        let failed = manage_text(
            Purpose::General,
            ManageAction::Test,
            ModelState::Failed,
            Some(ErrorCode::Failed),
            42,
        );
        assert!(failed.contains("失败"));
        assert!(failed.contains("42 毫秒"));
    }

    #[test]
    fn a_synthetic_test_never_reads_as_a_verified_model_match() {
        let text = manage_text(
            Purpose::Vision,
            ManageAction::Test,
            ModelState::Ready,
            None,
            900,
        );
        assert!(text.contains("视觉理解 样例测试完成"));
        assert!(text.contains("合成样例"));
        assert!(text.contains("未校验输出内容或投影匹配"));
        // Load keeps its plain wording: it asserts only that a load happened.
        let load = manage_text(
            Purpose::Vision,
            ManageAction::Load,
            ModelState::Ready,
            None,
            900,
        );
        assert!(load.contains("加载完成"));
        assert!(!load.contains("合成样例"));
    }

    #[test]
    fn translation_sample_reports_both_directions_and_a_template_hint_on_failure() {
        let done = manage_text(
            Purpose::Translation,
            ManageAction::Test,
            ModelState::Ready,
            None,
            1_200,
        );
        assert!(done.contains("翻译 样例测试完成"));
        assert!(done.contains("固定中英双向样例"));
        assert!(done.contains("未校验翻译质量"));

        let failed = manage_text(
            Purpose::Translation,
            ManageAction::Test,
            ModelState::Failed,
            Some(ErrorCode::Failed),
            1_200,
        );
        assert!(failed.contains("恢复默认模板"));
    }
}
