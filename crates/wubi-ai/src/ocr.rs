//! Optional PaddleOCR-VL inference through llama.cpp's mtmd DLL.
//!
//! Image pixels and recognized text are never logged here.  The caller must
//! serialize this with other users of the supplied llama context/runtime.

use std::cell::RefCell;
use std::ffi::{c_char, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::core::{HSTRING, PCSTR};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_WITH_ALTERED_SEARCH_PATH,
};

use crate::llama::{Api, Ptr, PROCESS_DECODE};

const N_CTX: u32 = 2048;
const N_BATCH: u32 = 512;
const MAX_TOKENS: usize = 1024;
const MAX_SIDE: u32 = 16_384;
const DEADLINE: Duration = Duration::from_secs(120);

#[repr(C)]
#[derive(Clone, Copy)]
struct MtmdParams {
    use_gpu: bool,
    device: Ptr,
    print_timings: bool,
    n_threads: i32,
    image_marker: *const c_char,
    media_marker: *const c_char,
    flash_attn_type: i32,
    warmup: bool,
    image_min_tokens: i32,
    image_max_tokens: i32,
    cb_eval: Ptr,
    cb_eval_user_data: Ptr,
    batch_max_tokens: i32,
    progress_callback: Option<unsafe extern "C" fn(f32, Ptr) -> bool>,
    progress_callback_user_data: Ptr,
}

#[repr(C)]
struct InputText {
    text: *const c_char,
    text_len: usize,
    add_special: bool,
    parse_special: bool,
}

type DefaultParams = unsafe extern "C" fn() -> MtmdParams;
type Init = unsafe extern "C" fn(*const c_char, Ptr, MtmdParams) -> Ptr;
type Free = unsafe extern "C" fn(Ptr);
type Marker = unsafe extern "C" fn() -> *const c_char;
type BitmapInit = unsafe extern "C" fn(u32, u32, *const u8) -> Ptr;
type Tokenize = unsafe extern "C" fn(Ptr, Ptr, *const InputText, *const Ptr, usize) -> i32;
type Eval = unsafe extern "C" fn(Ptr, Ptr, Ptr, i32, i32, i32, bool, *mut i32) -> i32;

struct MtmdApi {
    lib: HMODULE,
    params: DefaultParams,
    init: Init,
    free: Free,
    marker: Marker,
    bitmap_init: BitmapInit,
    bitmap_free: Free,
    chunks_init: unsafe extern "C" fn() -> Ptr,
    chunks_free: Free,
    tokenize: Tokenize,
    eval: Eval,
}

impl MtmdApi {
    fn load(dir: &Path) -> Result<Self, String> {
        let file = dir.join("mtmd.dll");
        if !file.is_file() {
            return Err(format!("mtmd DLL not found: {}", file.display()));
        }
        let lib = unsafe {
            LoadLibraryExW(
                &HSTRING::from(file.as_os_str()),
                None,
                LOAD_WITH_ALTERED_SEARCH_PATH,
            )
        }
        .map_err(|e| format!("cannot load {}: {e}", file.display()))?;
        macro_rules! get {
            ($name:literal, $ty:ty) => {{
                let p = unsafe { GetProcAddress(lib, PCSTR(concat!($name, "\0").as_ptr())) }
                    .ok_or_else(|| format!("mtmd.dll does not export {}", $name));
                match p {
                    Ok(p) => unsafe {
                        std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(p)
                    },
                    Err(e) => {
                        unsafe {
                            let _ = FreeLibrary(lib);
                        }
                        return Err(e);
                    }
                }
            }};
        }
        Ok(Self {
            lib,
            params: get!("mtmd_context_params_default", DefaultParams),
            init: get!("mtmd_init_from_file", Init),
            free: get!("mtmd_free", Free),
            marker: get!("mtmd_default_marker", Marker),
            bitmap_init: get!("mtmd_bitmap_init", BitmapInit),
            bitmap_free: get!("mtmd_bitmap_free", Free),
            chunks_init: get!("mtmd_input_chunks_init", unsafe extern "C" fn() -> Ptr),
            chunks_free: get!("mtmd_input_chunks_free", Free),
            tokenize: get!("mtmd_tokenize", Tokenize),
            eval: get!("mtmd_helper_eval_chunks", Eval),
        })
    }
}

impl Drop for MtmdApi {
    fn drop(&mut self) {
        unsafe {
            let _ = FreeLibrary(self.lib);
        }
    }
}

struct Guard(Ptr, Free);
impl Drop for Guard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { (self.1)(self.0) }
        }
    }
}

struct Cache {
    api_addr: usize,
    dll_dir: PathBuf,
    model_path: PathBuf,
    projector_path: PathBuf,
    gpu: bool,
    /// True when the cache was last used for an original-image question, so
    /// the management status can report the correct image purpose.
    vision: bool,
    // Field order is intentional: dependent objects are freed before the DLL.
    mm: Guard,
    model: Guard,
    mtmd: MtmdApi,
}

/// What the calling thread's cache really holds. Paths stay inside this
/// process; the management protocol only reports the file name and size.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheInfo {
    pub model: PathBuf,
    pub projector: PathBuf,
    pub gpu: bool,
    pub vision: bool,
}

thread_local! {
    static CACHE: RefCell<Option<Cache>> = const { RefCell::new(None) };
}

pub fn resident_gpu(model: &Path, projector: &Path) -> bool {
    CACHE.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|c| c.gpu && c.model_path == model && c.projector_path == projector)
    })
}

/// Reads the cache owned by the calling thread. This never loads anything.
pub fn cache_info() -> Option<CacheInfo> {
    CACHE.with(|slot| {
        slot.borrow().as_ref().map(|cached| CacheInfo {
            model: cached.model_path.clone(),
            projector: cached.projector_path.clone(),
            gpu: cached.gpu,
            vision: cached.vision,
        })
    })
}

/// Releases the model and projector cached by the calling thread.
pub fn clear_cache() {
    CACHE.with(|cache| *cache.borrow_mut() = None);
}

/// Loads (or reuses) the cache on the calling thread without running inference.
/// A configuration change replaces the old model and projector before the new
/// pair is loaded; the old pair is dropped first so two models never overlap.
pub fn ensure_loaded(
    api: &'static Api,
    dll_dir: &Path,
    model: &Path,
    projector: &Path,
    gpu: bool,
    vision: bool,
) -> Result<(), String> {
    if !model.is_file() || !projector.is_file() {
        return Err("OCR model or projector file not found".into());
    }
    CACHE.with(|slot| load_cache(&mut slot.borrow_mut(), api, dll_dir, model, projector, gpu, vision))
}

fn load_cache(
    slot: &mut Option<Cache>,
    api: &'static Api,
    dll_dir: &Path,
    model: &Path,
    projector: &Path,
    gpu: bool,
    vision: bool,
) -> Result<(), String> {
    let api_addr = api as *const Api as usize;
    let matches = slot.as_ref().is_some_and(|c| {
        c.api_addr == api_addr
            && c.dll_dir == dll_dir
            && c.model_path == model
            && c.projector_path == projector
            && c.gpu == gpu
    });
    if matches {
        if let Some(cached) = slot.as_mut() {
            cached.vision = vision;
        }
        return Ok(());
    }
    *slot = None;
    let model_c = CString::new(model.to_str().ok_or("OCR model path is not Unicode")?)
        .map_err(|_| "bad OCR model path".to_string())?;
    let projector_c = CString::new(projector.to_str().ok_or("projector path is not Unicode")?)
        .map_err(|_| "bad projector path".to_string())?;
    let mtmd = MtmdApi::load(dll_dir)?;
    unsafe {
        let mut mp = (api.llama_model_default_params)();
        mp.n_gpu_layers = if gpu { 99 } else { 0 };
        let loaded_model = Guard(
            (api.llama_model_load_from_file)(model_c.as_ptr(), mp),
            api.llama_model_free,
        );
        if loaded_model.0.is_null() {
            return Err("llama.cpp could not load OCR model".into());
        }
        let mut opts = (mtmd.params)();
        opts.use_gpu = gpu;
        opts.n_threads =
            std::thread::available_parallelism().map_or(4, |n| n.get().min(8)) as i32;
        opts.print_timings = false;
        opts.image_min_tokens = 64;
        opts.image_max_tokens = 1024;
        opts.batch_max_tokens = 1024;
        let mm = Guard(
            (mtmd.init)(projector_c.as_ptr(), loaded_model.0, opts),
            mtmd.free,
        );
        if mm.0.is_null() {
            return Err("mtmd could not load OCR projector".into());
        }
        *slot = Some(Cache {
            api_addr,
            dll_dir: dll_dir.into(),
            model_path: model.into(),
            projector_path: projector.into(),
            gpu,
            vision,
            mm,
            model: loaded_model,
            mtmd,
        });
    }
    Ok(())
}

struct Abort<'a> {
    cancel: &'a AtomicBool,
    deadline: Instant,
}
unsafe extern "C" fn should_abort(data: Ptr) -> bool {
    let state = unsafe { &*(data as *const Abort<'_>) };
    state.cancel.load(Ordering::Acquire) || Instant::now() >= state.deadline
}

/// Recognize one tightly-packed RGB image. With `table`, returns the model's
/// raw OTSL output; otherwise returns raw OCR text (outer whitespace removed).
pub fn recognize(
    api: &'static Api,
    dll_dir: &Path,
    model: &Path,
    projector: &Path,
    gpu: bool,
    width: u32,
    height: u32,
    rgb: &[u8],
    table: bool,
    cancel: &AtomicBool,
) -> Result<String, String> {
    infer(
        api,
        dll_dir,
        model,
        projector,
        gpu,
        width,
        height,
        rgb,
        if table { "table" } else { "ocr" },
        "",
        cancel,
    )
}

fn upscale_small(width: u32, height: u32, rgb: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let short = width.min(height);
    if short >= 512 {
        return None;
    }
    let factor = (512_u32.div_ceil(short)).min(4);
    let (w, h) = (width.checked_mul(factor)?, height.checked_mul(factor)?);
    if w > MAX_SIDE || h > MAX_SIDE {
        return None;
    }
    let mut out = vec![0; w as usize * h as usize * 3];
    for y in 0..h as usize {
        for x in 0..w as usize {
            let src = ((y / factor as usize) * width as usize + x / factor as usize) * 3;
            let dst = (y * w as usize + x) * 3;
            out[dst..dst + 3].copy_from_slice(&rgb[src..src + 3]);
        }
    }
    Some((w, h, out))
}

fn vision_prompt(marker: &str, question: &str) -> Result<String, String> {
    let q = question.trim();
    if q.is_empty() || q.len() > 2048 || q.contains(marker) || q.contains("<|") || q.contains('\0')
    {
        return Err("问题为空、过长或包含模型控制标记".into());
    }
    Ok(format!(
        "<|im_start|>user\n{marker}{q}<|im_end|>\n<|im_start|>assistant\n<think>\n\n</think>\n\n"
    ))
}

/// Runs OCR, table recognition, spotting overlay, or visual question answering.
/// The cache is local to the calling thread; every call gets a fresh llama context.
pub fn infer(
    api: &'static Api,
    dll_dir: &Path,
    model: &Path,
    projector: &Path,
    gpu: bool,
    width: u32,
    height: u32,
    rgb: &[u8],
    task: &str,
    question: &str,
    cancel: &AtomicBool,
) -> Result<String, String> {
    let pixels = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(3))
        .ok_or_else(|| "image dimensions overflow".to_string())?;
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE || rgb.len() != pixels {
        return Err("invalid RGB image dimensions or byte length".into());
    }
    if !model.is_file() || !projector.is_file() {
        return Err("OCR model or projector file not found".into());
    }
    if cancel.load(Ordering::Acquire) {
        return Err("OCR cancelled".into());
    }
    if !matches!(task, "ocr" | "table" | "overlay" | "vision") {
        return Err(format!("unsupported vision task: {task}"));
    }
    if task == "vision" && question.trim().is_empty() {
        return Err("vision question is empty".into());
    }
    let deadline = Instant::now() + DEADLINE;
    let abort = Abort { cancel, deadline };

    CACHE.with(|slot| -> Result<String, String> {
        let mut slot = slot.borrow_mut();
        load_cache(
            &mut slot,
            api,
            dll_dir,
            model,
            projector,
            gpu,
            task == "vision",
        )?;
        let cached = slot.as_ref().expect("cache initialized");
        let model = &cached.model;
        let mm = &cached.mm;
        let mtmd = &cached.mtmd;
        unsafe {
            let mut cp = (api.llama_context_default_params)();
            cp.n_ctx = if task == "vision" { 4096 } else { N_CTX };
            cp.n_batch = N_BATCH;
            cp.n_threads =
                std::thread::available_parallelism().map_or(4, |n| n.get().min(8)) as i32;
            cp.n_threads_batch = cp.n_threads;
            cp.offload_kqv = gpu;
            cp.op_offload = gpu;
            cp.abort_callback = should_abort as *const () as Ptr;
            cp.abort_callback_data = &abort as *const Abort<'_> as Ptr;
            let ctx = Guard((api.llama_init_from_model)(model.0, cp), api.llama_free);
            if ctx.0.is_null() {
                return Err("llama.cpp could not create OCR context".into());
            }
            if cancel.load(Ordering::Acquire) || Instant::now() >= deadline {
                return Err("OCR cancelled or timed out".into());
            }
            let scaled = if task == "vision" {
                None
            } else {
                upscale_small(width, height, rgb)
            };
            let (image_width, image_height, image_rgb) = scaled
                .as_ref()
                .map_or((width, height, rgb), |(w, h, data)| {
                    (*w, *h, data.as_slice())
                });
            let bitmap = Guard(
                (mtmd.bitmap_init)(image_width, image_height, image_rgb.as_ptr()),
                mtmd.bitmap_free,
            );
            let chunks = Guard((mtmd.chunks_init)(), mtmd.chunks_free);
            if bitmap.0.is_null() || chunks.0.is_null() {
                return Err("mtmd allocation failed".into());
            }
            let marker = (mtmd.marker)();
            if marker.is_null() {
                return Err("mtmd returned no media marker".into());
            }
            let marker = CStr::from_ptr(marker)
                .to_str()
                .map_err(|_| "invalid mtmd media marker")?;
            let prompt_text = match task {
                "ocr" => format!("<|begin_of_sentence|>User: {marker}OCR:\nAssistant:\n"),
                "table" => {
                    format!("<|begin_of_sentence|>User: {marker}Table Recognition:\nAssistant:\n")
                }
                "overlay" => format!("<|begin_of_sentence|>User: {marker}Spotting:\nAssistant:\n"),
                "vision" => vision_prompt(marker, question)?,
                _ => unreachable!(),
            };
            let prompt = CString::new(prompt_text).map_err(|_| "invalid vision prompt")?;
            let text = InputText {
                text: prompt.as_ptr(),
                text_len: prompt.as_bytes().len(),
                add_special: false,
                parse_special: true,
            };
            let images = [bitmap.0];
            let rc = (mtmd.tokenize)(mm.0, chunks.0, &text, images.as_ptr(), 1);
            if rc != 0 {
                return Err(format!("mtmd tokenize returned {rc}"));
            }
            let mut pos = 0;
            let rc = (mtmd.eval)(mm.0, ctx.0, chunks.0, 0, 0, N_BATCH as i32, true, &mut pos);
            if rc != 0 {
                return Err(if cancel.load(Ordering::Acquire) {
                    "OCR cancelled".into()
                } else {
                    format!("mtmd evaluation returned {rc}")
                });
            }

            let vocab = (api.llama_model_get_vocab)(model.0);
            let sampler = Guard((api.llama_sampler_init_greedy)(), api.llama_sampler_free);
            let batch = Guard((api.llama_batch_ext_init)(ctx.0), api.llama_batch_ext_free);
            if sampler.0.is_null() || batch.0.is_null() {
                return Err("llama allocation failed".into());
            }
            let mut output = Vec::new();
            for _ in 0..MAX_TOKENS {
                if cancel.load(Ordering::Acquire) {
                    return Err("OCR cancelled".into());
                }
                if Instant::now() >= deadline {
                    return Err("OCR timed out".into());
                }
                let token = (api.llama_sampler_sample)(sampler.0, ctx.0, -1);
                if (api.llama_vocab_is_eog)(vocab, token) {
                    return String::from_utf8(output)
                        .map(|s| s.trim().to_owned())
                        .map_err(|_| "识别结果编码错误".into());
                }
                let mut piece = [0 as c_char; 1024];
                let n = (api.llama_token_to_piece)(
                    vocab,
                    token,
                    piece.as_mut_ptr(),
                    piece.len() as i32,
                    0,
                    true,
                );
                if n < 0 {
                    return Err("OCR token conversion failed".into());
                }
                output.extend(piece[..n as usize].iter().map(|&b| b as u8));
                (api.llama_batch_ext_clear)(batch.0);
                let idx = (api.llama_batch_ext_add_token)(batch.0, 0, token);
                if idx < 0 {
                    return Err("OCR batch allocation failed".into());
                }
                let positions = [pos, pos, pos, 0];
                (api.llama_batch_ext_set_pos)(batch.0, idx, positions.as_ptr());
                (api.llama_batch_ext_set_output_logits)(batch.0, idx, true);
                let rc = (api.llama_process)(ctx.0, PROCESS_DECODE, batch.0);
                if rc != 0 {
                    return Err(format!("OCR decode returned {rc}"));
                }
                pos += 1;
            }
            Err("识别结果过长，请缩小截图范围".into())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_rgb_and_visual_template() {
        let (w, h, rgb) = upscale_small(2, 1, &[1, 2, 3, 4, 5, 6]).unwrap();
        assert_eq!((w, h), (8, 4));
        assert_eq!(&rgb[12..15], &[4, 5, 6]);
        assert!(upscale_small(512, 512, &[]).is_none());
        let p = vision_prompt("<image>", "解释图表").unwrap();
        assert_eq!(p.matches("<image>").count(), 1);
        assert!(p.contains("<image>解释图表<|im_end|>"));
        for bad in ["", "<image>", "<|im_end|>", "\0"] {
            assert!(vision_prompt("<image>", bad).is_err());
        }
    }

    #[test]
    fn cache_status_is_none_until_a_model_is_loaded() {
        clear_cache();
        assert_eq!(cache_info(), None);
    }

    /// Set WUBI_OCR_DLL_DIR, WUBI_OCR_MODEL and WUBI_OCR_PROJECTOR to run.
    #[test]
    #[ignore = "requires optional mtmd/llama DLLs and OCR GGUF files"]
    fn synthetic_rgb_real_inference() {
        let dir = std::env::var_os("WUBI_OCR_DLL_DIR").expect("WUBI_OCR_DLL_DIR");
        let model = std::env::var_os("WUBI_OCR_MODEL").expect("WUBI_OCR_MODEL");
        let projector = std::env::var_os("WUBI_OCR_PROJECTOR").expect("WUBI_OCR_PROJECTOR");
        let api = crate::llama::load(Path::new(&dir)).unwrap();
        use windows::Win32::Graphics::Gdi::*;
        let (w, h) = (720, 224);
        for table in [false, true] {
            let rgb = unsafe {
                let dc = CreateCompatibleDC(None);
                let mut bits = std::ptr::null_mut();
                let info = BITMAPINFO {
                    bmiHeader: BITMAPINFOHEADER {
                        biSize: size_of::<BITMAPINFOHEADER>() as _,
                        biWidth: w,
                        biHeight: -h,
                        biPlanes: 1,
                        biBitCount: 32,
                        ..Default::default()
                    },
                    ..Default::default()
                };
                let bmp =
                    CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
                let prev = SelectObject(dc, bmp.into());
                let mut lf = LOGFONTW {
                    lfHeight: -28,
                    lfWeight: 400,
                    lfQuality: ANTIALIASED_QUALITY,
                    ..Default::default()
                };
                for (dst, ch) in lf
                    .lfFaceName
                    .iter_mut()
                    .zip("Microsoft YaHei".encode_utf16())
                {
                    *dst = ch;
                }
                let font = CreateFontIndirectW(&lf);
                let old = SelectObject(dc, font.into());
                PatBlt(dc, 0, 0, w, h, WHITENESS).unwrap();
                let put = |x, y, s: &str| {
                    TextOutW(dc, x, y, &s.encode_utf16().collect::<Vec<_>>())
                        .ok()
                        .unwrap()
                };
                if table {
                    for (j, cell) in [
                        "商品", "数量", "单价", "金额", "苹果", "10", "5.50", "55.00", "香蕉",
                        "20", "3.20", "64.00",
                    ]
                    .iter()
                    .enumerate()
                    {
                        let x = 20 + 170 * (j as i32 % 4);
                        let y = 16 + 64 * (j as i32 / 4);
                        Rectangle(dc, x, y, x + 171, y + 65).ok().unwrap();
                        put(x + 18, y + 14, cell);
                    }
                } else {
                    put(30, 24, "牧龙五笔  截图识别测试");
                    put(30, 86, "Order ID: AB-1058   Total: 119.00");
                    put(30, 148, "请在 2026-12-31 前提交申请。");
                }
                GdiFlush().ok().unwrap();
                let rgb = std::slice::from_raw_parts(bits.cast::<u8>(), (w * h * 4) as usize)
                    .chunks_exact(4)
                    .flat_map(|c| [c[2], c[1], c[0]])
                    .collect::<Vec<_>>();
                SelectObject(dc, old);
                SelectObject(dc, prev);
                let _ = DeleteObject(font.into());
                let _ = DeleteObject(bmp.into());
                let _ = DeleteDC(dc);
                rgb
            };
            let out = recognize(
                api,
                Path::new(&dir),
                Path::new(&model),
                Path::new(&projector),
                std::env::var_os("WUBI_OCR_GPU").is_some(),
                w as u32,
                h as u32,
                &rgb,
                table,
                &AtomicBool::new(false),
            )
            .unwrap();
            assert!(!out.is_empty());
            if table {
                let t = crate::screenshot_table::Table::from_paddle(&out)
                    .unwrap()
                    .to_excel_tsv()
                    .unwrap();
                assert_eq!(t.literal_cells, 12);
                let decoded = t
                    .text
                    .split("\r\n")
                    .map(|row| {
                        row.split('\t')
                            .map(|cell| cell.strip_prefix('\'').expect("Excel literal prefix"))
                            .collect::<Vec<_>>()
                            .join("\t")
                    })
                    .collect::<Vec<_>>()
                    .join("\r\n");
                assert_eq!(
                    decoded,
                    "商品\t数量\t单价\t金额\r\n苹果\t10\t5.50\t55.00\r\n香蕉\t20\t3.20\t64.00"
                );
            } else {
                assert!(
                    out.contains("牧龙五笔") && out.contains("AB-1058") && out.contains("119.00"),
                    "{out}"
                );
            }
        }
    }
}
