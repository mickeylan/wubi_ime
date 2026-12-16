//! A screen process owns the pixels and releases OCR before requesting translation.
use crate::{llama, ocr, screenshot_table::Table, settings};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use wubi_ai_proto::{ErrorCode, Request, Response, Target, win};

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
    if !settings::enabled() {
        return Err("请先启用 AI 划词助手".into());
    }
    if text.len() > wubi_ai_proto::MAX_TEXT {
        return Err("文字过长，请缩小截图范围".into());
    }
    let id = std::process::id().rotate_left(16) | 0xfffe;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(win::call(
            Request::Translate {
                id,
                target: Target::Auto,
                text,
            },
            Duration::from_secs(90),
        ));
    });
    let until = Instant::now() + Duration::from_secs(91);
    loop {
        if cancel.load(Ordering::Acquire) || Instant::now() >= until {
            let _ = win::call(Request::Cancel { id }, Duration::from_secs(2));
            return Err("翻译已取消或超时".into());
        }
        match rx.recv_timeout(Duration::from_millis(80)) {
            Ok(Ok(Response::Text { id: got, text })) if got == id && !text.trim().is_empty() => {
                return Ok(text);
            }
            Ok(Ok(Response::Error {
                code: ErrorCode::Loading | ErrorCode::Busy,
                ..
            })) => return Err("翻译模型加载中或繁忙，请稍后重试".into()),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            _ => return Err("翻译失败，请检查 AI 服务和翻译模型".into()),
        }
    }
}

pub fn process(
    task: &str,
    dir: &Path,
    width: u32,
    height: u32,
    rgb: &[u8],
    cancel: &AtomicBool,
) -> Result<(String, String), String> {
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
    let api = llama::load(dir).map_err(|_| "无法加载本地 llama 运行库")?;
    let gpu = can_offload(api, bytes);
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
