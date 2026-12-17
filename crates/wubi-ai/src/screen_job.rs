//! The screen worker owns all pixels. Only text goes to the translation service.
#[path = "overlay.rs"]
mod overlay;
use std::sync::atomic::AtomicUsize;
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use wubi_ai_proto::{ManageAction, ModelState, Purpose};

type Job = Box<dyn FnOnce() + Send>;
/// Re-read the idle setting at least this often, so a change applies without
/// restarting the screenshot worker.
const SETTINGS_POLL: Duration = Duration::from_secs(5);
/// Upper bound for one manual image operation. The parent's pipe timeout is
/// slightly larger so it can always receive this process's final answer.
const MANAGE_TIMEOUT: Duration = Duration::from_secs(120);
/// A fixed, compiled-in RGB sample for the manual test action. It is generated
/// here, never captured from the screen or read from a user file.
const SAMPLE_SIDE: u32 = 32;
const TEST_QUESTION: &str = "合成测试：描述这张图片。";

/// Whether the OCR/vision cache has been unused for the configured deadline.
/// `None` (the `0` setting) means never free it automatically.
fn unload_due(idle: Duration, limit: Option<Duration>) -> bool {
    limit.is_some_and(|limit| idle >= limit)
}

/// Why a resident image cache should be dropped. Both services share the same
/// idle setting, and the settings page promises that turning AI off or changing
/// the configured files also releases the cache, even when the timer is off.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Release {
    Keep,
    AiDisabled,
    Reconfigured,
    Idle,
}

fn release_reason(
    enabled: bool,
    matches_config: bool,
    idle: Duration,
    limit: Option<Duration>,
) -> Release {
    if !enabled {
        return Release::AiDisabled;
    }
    if !matches_config {
        return Release::Reconfigured;
    }
    if unload_due(idle, limit) {
        return Release::Idle;
    }
    Release::Keep
}

/// Whether the resident pair is still exactly what the settings name. A
/// cleared or replaced path releases the old cache instead of leaving a model
/// resident that the next screenshot would silently replace.
fn matches_config(vision: bool, model: &Path, projector: &Path) -> bool {
    let purpose = if vision { Purpose::Vision } else { Purpose::Ocr };
    configured_paths(purpose).is_some_and(|(current_model, current_projector)| {
        current_model == model && current_projector == projector
    })
}

/// The real cache owned by the inference thread. `purpose` and the file fields
/// describe only a resident cache; `failure` records a failed manual load for
/// one purpose without hiding a cache that is still resident for the other.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageStatus {
    pub purpose: Option<Purpose>,
    pub state: ModelState,
    pub error: Option<ErrorCode>,
    pub model: Option<String>,
    pub model_bytes: Option<u64>,
    pub failure: Option<(Purpose, ErrorCode)>,
    /// Internal path facts for configuration-change checks; never serialized.
    pub model_path: Option<PathBuf>,
    pub projector_path: Option<PathBuf>,
}

impl Default for ImageStatus {
    fn default() -> Self {
        Self {
            purpose: None,
            state: ModelState::NotLoaded,
            error: None,
            model: None,
            model_bytes: None,
            failure: None,
            model_path: None,
            projector_path: None,
        }
    }
}

fn status_slot() -> &'static Mutex<ImageStatus> {
    static STATUS: OnceLock<Mutex<ImageStatus>> = OnceLock::new();
    STATUS.get_or_init(|| Mutex::new(ImageStatus::default()))
}

fn queued_jobs() -> &'static AtomicUsize {
    static QUEUED: AtomicUsize = AtomicUsize::new(0);
    &QUEUED
}

fn management_active() -> &'static AtomicBool {
    static ACTIVE: AtomicBool = AtomicBool::new(false);
    &ACTIVE
}

fn file_name(path: &Path) -> Option<String> {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty() && name.len() <= wubi_ai_proto::MAX_MODEL_NAME)
        .map(str::to_owned)
}

/// Copies the calling thread's real cache into the shared status. Only the
/// inference thread calls this, so the thread-local cache is the truth.
fn publish_cache(state: ModelState, error: Option<ErrorCode>) {
    let info = ocr::cache_info();
    let purpose = info
        .as_ref()
        .map(|cache| if cache.vision { Purpose::Vision } else { Purpose::Ocr });
    let model = info.as_ref().and_then(|cache| file_name(&cache.model));
    let model_bytes = info
        .as_ref()
        .and_then(|cache| std::fs::metadata(&cache.model).ok())
        .map(|metadata| metadata.len());
    let mut status = status_slot().lock().unwrap();
    status.purpose = purpose;
    status.state = state;
    status.error = error;
    status.model = model;
    status.model_bytes = model_bytes;
    status.model_path = info.as_ref().map(|cache| cache.model.clone());
    status.projector_path = info.as_ref().map(|cache| cache.projector.clone());
    if state == ModelState::Ready || state == ModelState::Running {
        clear_failure(&mut status, purpose);
    }
}

/// A success for one purpose proves nothing about the other: a failed vision
/// load must stay visible until vision itself succeeds or the cache is cleared.
fn clear_failure(status: &mut ImageStatus, purpose: Option<Purpose>) {
    if status.failure.is_some_and(|(failed, _)| Some(failed) == purpose) {
        status.failure = None;
    }
}

fn publish_start(purpose: Purpose, model: &Path, projector: &Path) {
    let resident = ocr::cache_info().is_some_and(|cache| {
        cache.model == model && cache.projector == projector
    });
    let state = if resident {
        ModelState::Running
    } else {
        ModelState::Loading
    };
    {
        let mut status = status_slot().lock().unwrap();
        status.purpose = Some(purpose);
        status.state = state;
        status.error = None;
        status.model = file_name(model);
        status.model_bytes = std::fs::metadata(model).ok().map(|metadata| metadata.len());
        status.model_path = Some(model.into());
        status.projector_path = Some(projector.into());
    }
}

fn publish_failure(purpose: Purpose, code: ErrorCode) {
    let mut status = status_slot().lock().unwrap();
    status.failure = Some((purpose, code));
    if status.purpose.is_none() {
        status.state = ModelState::Failed;
        status.error = Some(code);
    }
}

fn publish_idle() {
    let mut status = status_slot().lock().unwrap();
    *status = ImageStatus::default();
}

/// A snapshot for the management channel. It never loads a model or reads a
/// user file; the values are whatever the inference thread last observed.
pub fn image_status() -> ImageStatus {
    status_slot().lock().unwrap().clone()
}

/// Whether a job is queued or running. A manual operation must not queue behind
/// pixels; it returns Busy instead so the screenshot path is never delayed.
pub fn busy() -> bool {
    queued_jobs().load(Ordering::Acquire) != 0
        || management_active().load(Ordering::Acquire)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManageReport {
    pub state: ModelState,
    pub error: Option<ErrorCode>,
}

impl ManageReport {
    fn busy() -> Self {
        let state = status_slot().lock().unwrap().state;
        Self {
            state,
            error: Some(ErrorCode::Busy),
        }
    }

    fn unsupported() -> Self {
        Self {
            state: ModelState::NotLoaded,
            error: Some(ErrorCode::Unsupported),
        }
    }
}

struct ManageGuard;
impl Drop for ManageGuard {
    fn drop(&mut self) {
        management_active().store(false, Ordering::Release);
    }
}

pub fn dispatch(job: impl FnOnce() + Send + 'static) {
    static WORK: OnceLock<mpsc::Sender<Job>> = OnceLock::new();
    let tx = WORK.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        std::thread::spawn(move || {
            let mut last_job = Instant::now();
            loop {
                let limit = settings::idle_seconds();
                let wait = limit.map_or(SETTINGS_POLL, |limit| limit.min(SETTINGS_POLL));
                match rx.recv_timeout(wait) {
                    Ok(run) => {
                        run();
                        queued_jobs().fetch_sub(1, Ordering::AcqRel);
                        last_job = Instant::now();
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        // Jobs run inline on this thread, so no inference is
                        // running here. A manual operation starts on the command
                        // thread and may not have queued its job yet; never
                        // release a cache out from under it.
                        if management_active().load(Ordering::Acquire)
                            || queued_jobs().load(Ordering::Acquire) != 0
                        {
                            continue;
                        }
                        if let Some(cache) = ocr::cache_info() {
                            let matches =
                                matches_config(cache.vision, &cache.model, &cache.projector);
                            if release_reason(
                                settings::enabled(),
                                matches,
                                last_job.elapsed(),
                                limit,
                            ) != Release::Keep
                            {
                                ocr::clear_cache();
                                publish_idle();
                                last_job = Instant::now();
                            }
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
        tx
    });
    queued_jobs().fetch_add(1, Ordering::AcqRel);
    if tx.send(Box::new(job)).is_err() {
        queued_jobs().fetch_sub(1, Ordering::AcqRel);
    }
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
    publish_start(if vision { Purpose::Vision } else { Purpose::Ocr }, &model, &projector);
    let raw = ocr::infer(
        api, dir, &model, &projector, gpu, width, height, rgb, task, question, cancel,
    );
    if raw.is_ok() {
        publish_cache(ModelState::Ready, None);
    } else {
        publish_cache(ModelState::Failed, None);
    }
    if vision {
        ocr::clear_cache();
        publish_idle();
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

/// Reads the configured paths for one image purpose. A blank or missing file is
/// treated as not configured; the caller never receives a path from a client.
pub fn configured_paths(purpose: Purpose) -> Option<(PathBuf, PathBuf)> {
    let pair = match purpose {
        Purpose::Ocr => (
            settings::read_string("AiOcrModelPath").map(PathBuf::from),
            settings::read_string("AiOcrProjectorPath").map(PathBuf::from),
        ),
        Purpose::Vision => (
            settings::general_model_path(),
            settings::vision_projector_path(),
        ),
        Purpose::Translation | Purpose::General => return None,
    };
    match pair {
        (Some(model), Some(projector)) if model.is_file() && projector.is_file() => {
            Some((model, projector))
        }
        _ => None,
    }
}

fn image_gpu(api: &llama::Api, model: &Path, projector: &Path, vision: bool) -> bool {
    let bytes = [model, projector]
        .iter()
        .map(|path| std::fs::metadata(path).map_or(0, |metadata| metadata.len()))
        .sum::<u64>();
    let needed = if ocr::resident_gpu(model, projector) {
        0
    } else {
        bytes
    };
    can_offload(api, needed.saturating_add(if vision { 1 << 30 } else { 0 }))
}

/// A fixed 32×32 RGB sample: white with a black cross. It is compiled in and
/// never captured from the screen; it only proves that the configured pair can
/// load and run one inference.
fn synthetic_sample() -> Vec<u8> {
    let side = SAMPLE_SIDE as usize;
    let mut rgb = vec![255u8; side * side * 3];
    let mut put = |x: usize, y: usize| {
        let at = (y * side + x) * 3;
        rgb[at..at + 3].fill(0);
    };
    for y in 8..24 {
        for x in 13..19 {
            put(x, y);
        }
    }
    for y in 13..19 {
        for x in 8..24 {
            put(x, y);
        }
    }
    rgb
}

fn report_for(purpose: Purpose) -> ManageReport {
    let status = status_slot().lock().unwrap();
    // A failed operation is reported even if an older cache for the same
    // purpose is still resident; a successful load or idle release clears it.
    if let Some((_, code)) = status.failure.filter(|(failed, _)| *failed == purpose) {
        return ManageReport {
            state: ModelState::Failed,
            error: Some(code),
        };
    }
    if status.purpose == Some(purpose) && status.state != ModelState::NotLoaded {
        return ManageReport {
            state: status.state,
            error: status.error,
        };
    }
    ManageReport {
        state: ModelState::NotLoaded,
        error: None,
    }
}

/// Runs one manual image operation on the inference thread. Pixels for the test
/// are synthesized above; the request cannot carry a path or user text. A busy
/// worker returns at once instead of queueing behind a screenshot.
pub fn image_manage(
    purpose: Purpose,
    action: ManageAction,
    cancel: Arc<AtomicBool>,
    dir: &Path,
) -> ManageReport {
    if !purpose.has_vision_files() {
        return ManageReport::unsupported();
    }
    if management_active().load(Ordering::Acquire)
        || queued_jobs().load(Ordering::Acquire) != 0
    {
        return ManageReport::busy();
    }
    if management_active()
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return ManageReport::busy();
    }
    let _guard = ManageGuard;
    if action == ManageAction::Unload {
        let (tx, rx) = mpsc::channel();
        dispatch(move || {
            ocr::clear_cache();
            publish_idle();
            let _ = tx.send(());
        });
        let _ = rx.recv_timeout(Duration::from_secs(5));
        return report_for(purpose);
    }
    let Some((model, projector)) = configured_paths(purpose) else {
        publish_failure(purpose, ErrorCode::NoModel);
        return report_for(purpose);
    };
    if cancel.load(Ordering::Acquire) {
        let mut report = report_for(purpose);
        report.state = ModelState::Failed;
        report.error = Some(ErrorCode::Failed);
        return report;
    }
    publish_start(purpose, &model, &projector);
    let (tx, rx) = mpsc::channel();
    let dir = dir.to_path_buf();
    let test = action == ManageAction::Test;
    let cancel = cancel.clone();
    let vision = purpose == Purpose::Vision;
    dispatch(move || {
        let result = (|| -> Result<(), ErrorCode> {
            let api = runtime(&dir).map_err(|_| ErrorCode::Failed)?;
            let gpu = image_gpu(api, &model, &projector, vision);
            ocr::ensure_loaded(api, &dir, &model, &projector, gpu, vision)
                .map_err(|_| ErrorCode::Failed)?;
            publish_cache(ModelState::Ready, None);
            if !test {
                return Ok(());
            }
            publish_cache(ModelState::Running, None);
            let rgb = synthetic_sample();
            ocr::infer(
                api,
                &dir,
                &model,
                &projector,
                gpu,
                SAMPLE_SIDE,
                SAMPLE_SIDE,
                &rgb,
                if vision { "vision" } else { "ocr" },
                if vision { TEST_QUESTION } else { "" },
                &cancel,
            )
            .map_err(|_| ErrorCode::Failed)?;
            Ok(())
        })();
        match result {
            Ok(()) => publish_cache(ModelState::Ready, None),
            Err(code) => {
                let same_cache = ocr::cache_info().is_some_and(|cache| {
                    (if cache.vision { Purpose::Vision } else { Purpose::Ocr }) == purpose
                });
                if same_cache {
                    // Cancellation or a failed synthetic test does not evict a
                    // cache that is still resident; report that real state and
                    // let the manage reply carry the operation failure.
                    publish_cache(ModelState::Ready, None);
                } else {
                    publish_failure(purpose, code);
                    if ocr::cache_info().is_none() {
                        publish_cache(ModelState::Failed, Some(code));
                    }
                }
            }
        }
        let _ = tx.send(result);
    });
    match rx.recv_timeout(MANAGE_TIMEOUT) {
        Ok(Ok(())) => report_for(purpose),
        Ok(Err(code)) => ManageReport {
            state: ModelState::Failed,
            error: Some(code),
        },
        Err(_) => {
            publish_failure(purpose, ErrorCode::Failed);
            ManageReport {
                state: ModelState::Failed,
                error: Some(ErrorCode::Failed),
            }
        }
    }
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
    publish_start(Purpose::Ocr, &model, &projector);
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
    );
    if raw.is_ok() {
        publish_cache(ModelState::Ready, None);
    } else {
        publish_cache(ModelState::Failed, None);
    }
    let raw = raw?;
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

    /// The queue and manual-operation flag are process-wide, so tests that use
    /// them must not observe another test mid-flight.
    fn test_serial() -> &'static Mutex<()> {
        static SERIAL: OnceLock<Mutex<()>> = OnceLock::new();
        SERIAL.get_or_init(|| Mutex::new(()))
    }

    #[test]
    fn jobs_reuse_the_cache_owner_and_cancel_before_io() {
        let _serial = test_serial().lock().unwrap();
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
    fn idle_deadline_comes_from_the_shared_setting() {
        assert!(unload_due(
            Duration::from_secs(60),
            Some(Duration::from_secs(60))
        ));
        assert!(!unload_due(
            Duration::from_secs(59),
            Some(Duration::from_secs(60))
        ));
        assert!(unload_due(
            Duration::from_secs(30),
            Some(Duration::from_secs(30))
        ));
        assert!(
            !unload_due(Duration::from_secs(86_400), None),
            "0 disables automatic release"
        );
    }

    #[test]
    fn disabling_ai_or_changing_files_releases_a_resident_cache() {
        let idle = Duration::from_secs(1);
        let limit = Some(Duration::from_secs(60));
        assert_eq!(release_reason(true, true, idle, limit), Release::Keep);
        assert_eq!(
            release_reason(true, true, Duration::from_secs(60), limit),
            Release::Idle
        );
        assert_eq!(
            release_reason(true, false, idle, limit),
            Release::Reconfigured
        );
        assert_eq!(release_reason(false, true, idle, limit), Release::AiDisabled);
        assert_eq!(
            release_reason(false, true, idle, None),
            Release::AiDisabled,
            "0 disables the timer, not the explicit release paths"
        );
        assert_eq!(
            release_reason(true, false, idle, None),
            Release::Reconfigured,
            "a replaced or cleared file releases even without a timer"
        );
        assert_eq!(
            release_reason(true, true, Duration::from_secs(86_400), None),
            Release::Keep
        );
    }

    #[test]
    fn a_successful_purpose_keeps_the_other_purposes_failure_visible() {
        let mut status = ImageStatus {
            failure: Some((Purpose::Vision, ErrorCode::Failed)),
            ..ImageStatus::default()
        };
        clear_failure(&mut status, Some(Purpose::Ocr));
        assert_eq!(
            status.failure,
            Some((Purpose::Vision, ErrorCode::Failed)),
            "an OCR success says nothing about the failed vision projector"
        );
        clear_failure(&mut status, None);
        assert_eq!(status.failure, Some((Purpose::Vision, ErrorCode::Failed)));
        clear_failure(&mut status, Some(Purpose::Vision));
        assert_eq!(status.failure, None);
    }

    #[test]
    fn the_test_sample_is_bounded_and_synthetic() {
        let rgb = synthetic_sample();
        assert_eq!(rgb.len(), (SAMPLE_SIDE * SAMPLE_SIDE * 3) as usize);
        assert!(rgb.chunks_exact(3).any(|pixel| pixel == [0, 0, 0]));
        assert!(rgb.chunks_exact(3).any(|pixel| pixel == [255, 255, 255]));
    }

    #[test]
    fn image_management_rejects_text_purposes_without_touching_anything() {
        let report = image_manage(
            Purpose::Translation,
            ManageAction::Load,
            Arc::new(AtomicBool::new(false)),
            Path::new(""),
        );
        assert_eq!(
            report,
            ManageReport {
                state: ModelState::NotLoaded,
                error: Some(ErrorCode::Unsupported)
            }
        );
    }

    #[test]
    fn unloading_an_image_cache_reports_the_real_empty_state() {
        let _serial = test_serial().lock().unwrap();
        let report = image_manage(
            Purpose::Ocr,
            ManageAction::Unload,
            Arc::new(AtomicBool::new(false)),
            Path::new(""),
        );
        assert_eq!(report.state, ModelState::NotLoaded);
        assert_eq!(report.error, None);
        assert!(!management_active().load(Ordering::Acquire));
    }

    #[test]
    fn a_cancelled_manual_test_never_loads_a_model() {
        let _serial = test_serial().lock().unwrap();
        let report = image_manage(
            Purpose::Ocr,
            ManageAction::Test,
            Arc::new(AtomicBool::new(true)),
            Path::new(""),
        );
        assert_ne!(report.state, ModelState::Ready);
        assert!(!management_active().load(Ordering::Acquire));
    }

    #[test]
    fn a_busy_manual_operation_never_clears_another_operations_guard() {
        let _serial = test_serial().lock().unwrap();
        management_active().store(true, Ordering::Release);
        let report = image_manage(
            Purpose::Ocr,
            ManageAction::Load,
            Arc::new(AtomicBool::new(false)),
            Path::new(""),
        );
        assert_eq!(report.error, Some(ErrorCode::Busy));
        assert!(
            management_active().load(Ordering::Acquire),
            "the second caller must leave the first guard intact"
        );
        management_active().store(false, Ordering::Release);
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
