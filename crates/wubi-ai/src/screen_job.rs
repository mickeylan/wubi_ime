//! The screen worker owns all pixels. Only text goes to the translation service.
#[path = "overlay.rs"]
mod overlay;
use std::sync::{mpsc, OnceLock};

type Job = Box<dyn FnOnce() + Send>;
pub fn dispatch(job: impl FnOnce() + Send + 'static) {
    static WORK: OnceLock<mpsc::Sender<Job>> = OnceLock::new();
    let tx = WORK.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::spawn(move || loop {
            match rx.recv_timeout(Duration::from_secs(60)) {
                Ok(run) => run(),
                Err(mpsc::RecvTimeoutError::Timeout) => ocr::clear_cache(),
                Err(_) => break,
            }
        });
        tx
    });
    let _ = tx.send(Box::new(job));
}

fn runtime(dir: &Path) -> Result<&'static llama::Api, String> {
    static API: OnceLock<Result<&'static llama::Api, String>> = OnceLock::new();
    API.get_or_init(|| llama::load(dir)).clone()
}

pub fn special(
    task: &str,
    dir: &Path,
    width: u32,
    height: u32,
    rgb: &[u8],
    question: &str,
    cancel: &AtomicBool,
) -> Result<(String, String, Option<Vec<u8>>), String> {
    if cancel.load(Ordering::Acquire) {
        return Err("已取消".into());
    }
    if !matches!(task, "vision" | "overlay") {
        return Err("未知图像操作".into());
    }
    if !settings::enabled() {
        return Err("请先启用 AI 助手".into());
    }
    let vision = task == "vision";
    let (model, projector) = if vision {
        wubi_ai_proto::validate_ocr_question("图片", question).map_err(|_| "请输入有效问题")?;
        let model = settings::read_string("AiGeneralModelPath")
            .map(PathBuf::from)
            .filter(|p| p.is_file())
            .ok_or("请先选择 Qwen3.5 通用模型")?;
        let proj = settings::vision_projector_path()
            .filter(|p| p.is_file())
            .ok_or("请先选择匹配的 Qwen 视觉投影 mmproj")?;
        (model, proj)
    } else {
        let get = |key| {
            settings::read_string(key)
                .map(PathBuf::from)
                .filter(|p| p.is_file())
                .ok_or("请配置 OCR 模型与投影")
        };
        (get("AiOcrModelPath")?, get("AiOcrProjectorPath")?)
    };
    let api = runtime(dir)?;
    if vision {
        ocr::clear_cache();
    }
    let bytes = [&model, &projector]
        .iter()
        .map(|p| p.metadata().map_or(0, |m| m.len()))
        .sum::<u64>();
    let needed = if ocr::resident_gpu(&model, &projector) {
        0
    } else {
        bytes
    };
    let gpu = can_offload(api, needed.saturating_add(if vision { 1 << 30 } else { 0 }));
    let raw = ocr::infer(
        api, dir, &model, &projector, gpu, width, height, rgb, task, question, cancel,
    );
    if vision {
        ocr::clear_cache();
    }
    let raw = raw?;
    if cancel.load(Ordering::Acquire) {
        return Err("已取消".into());
    }
    if raw.trim().is_empty() || raw.contains('\0') {
        return Err("没有可用结果".into());
    }
    if vision {
        return Ok((
            raw.replace("\r\n", "\n").replace('\n', "\r\n"),
            "原图视觉问答 · Qwen".into(),
            None,
        ));
    }
    let until = Instant::now() + Duration::from_secs(120);
    let image = overlay::render(&raw, width, height, rgb, |line| {
        if Instant::now() > until {
            return Err("翻译超时，建议缩小选区".into());
        }
        translate(line.to_string(), cancel)
    })?;
    Ok((String::new(), "原位翻译".into(), Some(image)))
}
use crate::{llama, ocr, screenshot_table::Table, settings};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use wubi_ai_proto::{win, ErrorCode, Request, Response, Target};

fn can_offload(api: &llama::Api, bytes: u64) -> bool {
    if settings::cpu_only() {
        return false;
    }
    unsafe {
        for i in 0..(api.ggml_backend_dev_count)() {
            let dev = (api.ggml_backend_dev_get)(i);
            if !dev.is_null() && (api.ggml_backend_dev_type)(dev) == 1 {
                let (mut free, mut total) = (0, 0);
                (api.ggml_backend_dev_memory)(dev, &mut free, &mut total);
                return free <= total && free as u64 >= bytes.saturating_add(1 << 30);
            }
        }
    }
    false
}

fn translate(text: String, cancel: &AtomicBool) -> Result<String, String> {
    if text.len() > wubi_ai_proto::MAX_TEXT {
        return Err("文字过长，请缩小截图范围".into());
    }
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
    let id = std::process::id().rotate_left(16) ^ SEQ.fetch_add(1, Ordering::Relaxed);
    call_text(
        Request::Translate {
            id,
            target: Target::Auto,
            text,
        },
        id,
        cancel,
    )
}

fn response_text(response: Response, id: u32, question: bool) -> Result<String, String> {
    match response {
        Response::Text { id: got, text } if got == id && !text.trim().is_empty() => Ok(text),
        Response::Error {
            code: ErrorCode::BadRequest,
            id: 0,
        } if question => {
            Err("当前 AI 服务可能为旧版本，请退出并重新启动 wubi-ai 后重试文字问答".into())
        }
        Response::Error {
            id: got,
            code: ErrorCode::Loading | ErrorCode::Busy,
        } if got == id => Err("模型加载中或繁忙，请稍后重试".into()),
        Response::Error {
            id: got,
            code: ErrorCode::NoModel,
        } if got == id => Err(if question {
            "请在设置中配置通用指令模型"
        } else {
            "请在设置中配置翻译模型"
        }
        .into()),
        _ => Err("处理失败，请检查 AI 服务及对应模型配置（文字不支持模型控制标记）".into()),
    }
}

fn call_text(request: Request, id: u32, cancel: &AtomicBool) -> Result<String, String> {
    if cancel.load(Ordering::Acquire) {
        return Err("已取消".into());
    }
    if !settings::enabled() {
        return Err("请先启用 AI 划词助手".into());
    }
    let question = matches!(request, Request::OcrQuestion { .. });
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(win::call(request, Duration::from_secs(90)));
    });
    let until = Instant::now() + Duration::from_secs(91);
    loop {
        if cancel.load(Ordering::Acquire) || Instant::now() >= until {
            let _ = win::call(Request::Cancel { id }, Duration::from_secs(2));
            return Err("AI 处理已取消或超时".into());
        }
        match rx.recv_timeout(Duration::from_millis(80)) {
            Ok(Ok(response)) => return response_text(response, id, question),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            _ => return Err("处理失败，请检查 AI 服务及对应模型配置".into()),
        }
    }
}

/// OCR finishes before the general service receives text.
/// Pixels never cross the pipe; no catalog or user configuration is written.
pub fn process_question(
    dir: &Path,
    width: u32,
    height: u32,
    rgb: &[u8],
    question: &str,
    cancel: &AtomicBool,
) -> Result<(String, String), String> {
    wubi_ai_proto::validate_ocr_question("OCR", question)
        .map_err(|_| "请输入有效问题（最多 2048 UTF-8 字节）")?;
    let (text, _) = process("ocr", dir, width, height, rgb, cancel)?;
    wubi_ai_proto::validate_ocr_question(&text, question)
        .map_err(|_| "识别文字过长或无效，请缩小截图范围")?;
    let id = std::process::id().rotate_left(16) | 0xfffd;
    let answer = call_text(
        Request::OcrQuestion {
            id,
            text,
            question: question.into(),
        },
        id,
        cancel,
    )?;
    Ok((
        answer.replace("\r\n", "\n").replace('\n', "\r\n"),
        "基于 OCR 文字的回答，未分析原图；请核对识别误差".into(),
    ))
}

pub fn process(
    task: &str,
    dir: &Path,
    width: u32,
    height: u32,
    rgb: &[u8],
    cancel: &AtomicBool,
) -> Result<(String, String), String> {
    if cancel.load(Ordering::Acquire) {
        return Err("已取消".into());
    }
    let path = |key| {
        settings::read_string(key)
            .map(PathBuf::from)
            .filter(|p| p.is_file())
            .ok_or("请在截图识别中选择 OCR 模型与视觉投影文件")
    };
    let model = path("AiOcrModelPath")?;
    let projector = path("AiOcrProjectorPath")?;
    let bytes = [&model, &projector]
        .iter()
        .map(|p| p.metadata().map_or(0, |m| m.len()))
        .sum();
    let api = runtime(dir)?;
    let gpu = can_offload(
        api,
        if ocr::resident_gpu(&model, &projector) {
            0
        } else {
            bytes
        },
    );
    let raw = ocr::recognize(
        api,
        dir,
        &model,
        &projector,
        gpu,
        width,
        height,
        rgb,
        task == "table",
        cancel,
    )?;
    if cancel.load(Ordering::Acquire) {
        return Err("已取消".into());
    }
    if raw.trim().is_empty() || raw.contains('\0') {
        return Err("未识别到有效文字".into());
    }
    let (text, hint) = match task {
        "table" => {
            let t = Table::from_paddle(&raw)
                .and_then(|t| t.to_excel_tsv())
                .map_err(|_| "表格结构不完整或不支持，请重新框选规则表格")?;
            (
                t.text,
                format!(
                    "可粘贴到 Excel，转义 {} 格，整理换行 {} 格",
                    t.literal_cells, t.flattened_cells
                ),
            )
        }
        "translate" => (translate(raw, cancel)?, "翻译完成".into()),
        "ocr" => (raw, "识别完成".into()),
        _ => return Err("未知截图任务".into()),
    };
    Ok((text.replace("\r\n", "\n").replace('\n', "\r\n"), hint))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jobs_reuse_the_cache_owner_and_cancel_before_io() {
        let (tx, rx) = mpsc::channel();
        for _ in 0..2 {
            let reply = tx.clone();
            dispatch(move || reply.send(std::thread::current().id()).unwrap());
        }
        let next = || rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(next(), next());
        for task in ["vision", "overlay"] {
            assert_eq!(
                special(
                    task,
                    Path::new(""),
                    2,
                    2,
                    &[0; 12],
                    "?",
                    &AtomicBool::new(true)
                )
                .unwrap_err(),
                "已取消"
            );
        }
    }

    #[test]
    fn replies_require_matching_ids_and_old_services_get_a_restart_hint() {
        assert_eq!(
            response_text(
                Response::Text {
                    id: 7,
                    text: "合成回答".into()
                },
                7,
                true
            )
            .unwrap(),
            "合成回答"
        );
        assert!(response_text(
            Response::Text {
                id: 6,
                text: "过期回答".into()
            },
            7,
            true
        )
        .is_err());
        let error = response_text(
            Response::Error {
                id: 0,
                code: ErrorCode::BadRequest,
            },
            7,
            true,
        )
        .unwrap_err();
        assert!(error.contains("重新启动 wubi-ai"));
        assert!(response_text(
            Response::Error {
                id: 7,
                code: ErrorCode::NoModel
            },
            7,
            true
        )
        .unwrap_err()
        .contains("通用指令模型"));
    }

    #[test]
    fn cancelled_jobs_never_read_settings_load_models_or_call_the_pipe() {
        let cancel = AtomicBool::new(true);
        for task in ["ocr", "translate", "table"] {
            assert_eq!(
                process(task, Path::new(""), 2, 2, &[0; 12], &cancel),
                Err("已取消".into())
            );
        }
        assert_eq!(
            process_question(Path::new(""), 2, 2, &[0; 12], "合成问题", &cancel),
            Err("已取消".into())
        );
    }

    #[test]
    fn invalid_questions_fail_before_ocr_or_any_io() {
        for question in [
            String::new(),
            " \r\n".into(),
            "q".repeat(wubi_ai_proto::MAX_QUESTION + 1),
            "q\0".into(),
        ] {
            assert_eq!(
                process_question(
                    Path::new(""),
                    2,
                    2,
                    &[0; 12],
                    &question,
                    &AtomicBool::new(false)
                ),
                Err("请输入有效问题（最多 2048 UTF-8 字节）".into())
            );
        }
    }
}
