//! Runtime binding to the llama.cpp C API (`include/llama.h` of v1.1.1).
//!
//! `llama.dll` and the ggml DLLs are loaded with `LoadLibraryExW` at startup,
//! so `wubi-ai.exe` builds without llama.cpp and starts (reporting "no model")
//! on machines where the DLLs are missing. The structs below are passed and
//! returned by value, so they must match the header byte for byte; the layout
//! tests pin them to offsets measured from the C header with MSVC x64.

use std::ffi::{CStr, CString, c_char, c_void};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::HMODULE;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW,
};
use windows::core::{HSTRING, PCSTR};

pub type Token = i32;
pub type Pos = i32;
pub type Ptr = *mut c_void;

pub type LogCallback = Option<unsafe extern "C" fn(level: i32, text: *const c_char, user: Ptr)>;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ModelParams {
    pub devices: *mut Ptr,
    pub tensor_buft_overrides: *const c_void,
    pub n_gpu_layers: i32,
    pub split_mode: i32,
    pub load_mode: i32,
    pub lazy_mode: i32,
    pub main_gpu: i32,
    pub tensor_split: *const f32,
    pub progress_callback: Ptr,
    pub progress_callback_user_data: Ptr,
    pub kv_overrides: *const c_void,
    pub vocab_only: bool,
    pub check_tensors: bool,
    pub use_extra_bufts: bool,
    pub no_host: bool,
    pub no_alloc: bool,
    pub load_mtp: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ContextParams {
    pub n_ctx: u32,
    pub n_batch: u32,
    pub n_ubatch: u32,
    pub n_seq_max: u32,
    pub n_rs_seq: u32,
    pub n_outputs_max: u32,
    pub n_outputs_max_per_seq: u32,
    pub n_threads: i32,
    pub n_threads_batch: i32,
    pub ctx_type: i32,
    pub rope_scaling_type: i32,
    pub pooling_type: i32,
    pub attention_type: i32,
    pub flash_attn_type: i32,
    pub rope_freq_base: f32,
    pub rope_freq_scale: f32,
    pub yarn_ext_factor: f32,
    pub yarn_attn_factor: f32,
    pub yarn_beta_fast: f32,
    pub yarn_beta_slow: f32,
    pub yarn_orig_ctx: u32,
    pub cb_eval: Ptr,
    pub cb_eval_user_data: Ptr,
    pub type_k: i32,
    pub type_v: i32,
    pub moe_cache_size: usize,
    pub moe_cache_cpu_share: f32,
    pub abort_callback: Ptr,
    pub abort_callback_data: Ptr,
    pub embeddings: bool,
    pub offload_kqv: bool,
    pub no_perf: bool,
    pub op_offload: bool,
    pub swa_full: bool,
    pub kv_unified: bool,
    pub samplers: Ptr,
    pub n_samplers: usize,
    pub ctx_other: Ptr,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct SamplerChainParams {
    pub no_perf: bool,
}

/// `enum llama_process_type`
pub const PROCESS_DECODE: i32 = 1;
/// `enum ggml_log_level`
const LOG_ERROR: i32 = 4;
/// `enum ggml_backend_dev_type`
pub const DEVICE_CPU: i32 = 0;

macro_rules! api {
    ($($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        /// Entry points resolved from llama.dll, ggml.dll and ggml-base.dll.
        #[allow(non_snake_case)]
        pub struct Api {
            $(pub $name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
        }

        impl Api {
            fn resolve(libs: &[HMODULE]) -> Result<Self, String> {
                Ok(Self {
                    // SAFETY: each symbol is cast to the signature declared in llama.h / ggml-backend.h.
                    $($name: unsafe { std::mem::transmute(symbol(libs, concat!(stringify!($name), "\0"))?) },)*
                })
            }
        }
    };
}

api! {
    llama_backend_init: fn();
    llama_log_set: fn(LogCallback, Ptr);
    llama_model_default_params: fn() -> ModelParams;
    llama_context_default_params: fn() -> ContextParams;
    llama_sampler_chain_default_params: fn() -> SamplerChainParams;
    llama_model_load_from_file: fn(*const c_char, ModelParams) -> Ptr;
    llama_model_free: fn(Ptr);
    llama_init_from_model: fn(Ptr, ContextParams) -> Ptr;
    llama_free: fn(Ptr);
    llama_model_get_vocab: fn(Ptr) -> Ptr;
    llama_vocab_n_tokens: fn(Ptr) -> i32;
    llama_vocab_is_eog: fn(Ptr, Token) -> bool;
    llama_tokenize: fn(Ptr, *const c_char, i32, *mut Token, i32, bool, bool) -> i32;
    llama_token_to_piece: fn(Ptr, Token, *mut c_char, i32, i32, bool) -> i32;
    llama_n_ctx: fn(Ptr) -> u32;
    llama_n_batch: fn(Ptr) -> u32;
    llama_get_memory: fn(Ptr) -> Ptr;
    llama_memory_clear: fn(Ptr, bool);
    llama_batch_ext_init: fn(Ptr) -> Ptr;
    llama_batch_ext_free: fn(Ptr);
    llama_batch_ext_clear: fn(Ptr);
    llama_batch_ext_add_token: fn(Ptr, i32, Token) -> i32;
    llama_batch_ext_set_pos: fn(Ptr, i32, *const Pos) -> bool;
    llama_batch_ext_set_output_logits: fn(Ptr, i32, bool) -> bool;
    llama_process: fn(Ptr, i32, Ptr) -> i32;
    llama_sampler_chain_init: fn(SamplerChainParams) -> Ptr;
    llama_sampler_chain_add: fn(Ptr, Ptr);
    llama_sampler_init_greedy: fn() -> Ptr;
    llama_sampler_init_penalties: fn(i32, i32, f32, f32, f32) -> Ptr;
    llama_sampler_sample: fn(Ptr, Ptr, i32) -> Token;
    llama_sampler_free: fn(Ptr);
    ggml_backend_load_all_from_path: fn(*const c_char);
    ggml_backend_reg_count: fn() -> usize;
    ggml_backend_dev_count: fn() -> usize;
    ggml_backend_dev_get: fn(usize) -> Ptr;
    ggml_backend_dev_name: fn(Ptr) -> *const c_char;
    ggml_backend_dev_description: fn(Ptr) -> *const c_char;
    ggml_backend_dev_type: fn(Ptr) -> i32;
    ggml_backend_dev_memory: fn(Ptr, *mut usize, *mut usize);
}

fn symbol(
    libs: &[HMODULE],
    name: &'static str,
) -> Result<unsafe extern "system" fn() -> isize, String> {
    libs.iter()
        .find_map(|&lib| unsafe { GetProcAddress(lib, PCSTR(name.as_ptr())) })
        .ok_or_else(|| {
            format!(
                "{} not exported by the llama.cpp DLLs",
                name.trim_end_matches('\0')
            )
        })
}

static VERBOSE: AtomicBool = AtomicBool::new(false);

/// llama.cpp's log sink. Only errors are shown unless `--verbose` is given;
/// the server never enables verbose output.
unsafe extern "C" fn log_sink(level: i32, text: *const c_char, _user: Ptr) {
    if (level == LOG_ERROR || VERBOSE.load(Ordering::Relaxed)) && !text.is_null() {
        let text = unsafe { CStr::from_ptr(text) };
        let _ = std::io::stderr().write_all(text.to_bytes());
    }
}

pub fn set_verbose(on: bool) {
    VERBOSE.store(on, Ordering::Relaxed);
}

/// Prefer the shipped runtime. CUDA 13 moved its Windows x64 DLLs to bin/x64.
/// The backend imports versioned filenames, so 12 and 13 can coexist.
fn cuda_runtime_dirs(dir: &Path) -> Vec<PathBuf> {
    let mut toolkits: Vec<(String, PathBuf)> = std::env::vars_os()
        .filter_map(|(name, value)| {
            let name = name.into_string().ok()?.to_ascii_uppercase();
            (name == "CUDA_PATH"
                || name.starts_with("CUDA_PATH_V12_")
                || name.starts_with("CUDA_PATH_V13_"))
            .then(|| (name, Path::new(&value).join("bin")))
        })
        .collect();
    // CUDA_PATH_V12_10 sorts after CUDA_PATH_V12_9 by minor number.
    let minor = |name: &str| {
        name.rsplit_once('_')
            .map(|(_, minor)| minor)
            .and_then(|m| m.parse::<u32>().ok())
    };
    toolkits.sort_by_key(|(name, _)| std::cmp::Reverse(minor(name)));
    let mut dirs = vec![dir.to_path_buf()];
    for (_, bin) in toolkits {
        for path in [bin.join("x64"), bin] {
            if !dirs.contains(&path) {
                dirs.push(path);
            }
        }
    }
    dirs.retain(|d| d.join("cudart64_13.dll").is_file() || d.join("cudart64_12.dll").is_file());
    dirs
}

/// Loads the llama.cpp DLLs from `dir` and initialises the backends found
/// there (CUDA when the driver and runtime are present, otherwise the best CPU
/// variant). Called once per process; the libraries stay loaded until exit.
pub fn load(dir: &Path) -> Result<&'static Api, String> {
    // Backend DLLs (ggml-cuda.dll) resolve their own dependencies such as
    // cudart64_12.dll through the normal search order, so put the DLL folder
    // and CUDA runtime directories on this process's PATH first. Without a runtime
    // ggml-cuda.dll fails to load and ggml falls back to the CPU backend.
    let mut path =
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect::<Vec<_>>();
    let mut front = cuda_runtime_dirs(dir);
    if !front.contains(&dir.to_path_buf()) {
        front.insert(0, dir.to_path_buf());
    }
    path.splice(0..0, front);
    if let Ok(joined) = std::env::join_paths(path) {
        // SAFETY: called during startup before any other thread exists.
        unsafe { std::env::set_var("PATH", joined) };
    }

    let mut libs = Vec::new();
    for name in ["ggml-base.dll", "ggml.dll", "llama.dll"] {
        let file = dir.join(name);
        let lib = unsafe {
            LoadLibraryExW(
                &HSTRING::from(file.as_os_str()),
                None,
                LOAD_WITH_ALTERED_SEARCH_PATH,
            )
        }
        .map_err(|e| format!("cannot load {}: {e}", file.display()))?;
        libs.push(lib);
    }
    let api: &'static Api = Box::leak(Box::new(Api::resolve(&libs)?));
    unsafe {
        (api.llama_log_set)(Some(log_sink), std::ptr::null_mut());
        if (api.ggml_backend_reg_count)() == 0 {
            let dir = CString::new(dir.to_string_lossy().as_bytes())
                .map_err(|_| "bad DLL folder".to_string())?;
            (api.ggml_backend_load_all_from_path)(dir.as_ptr());
        }
        (api.llama_backend_init)();
    }
    Ok(api)
}

/// The devices ggml registered, as `(name, description, is_cpu)`.
pub fn devices(api: &Api) -> Vec<(String, String, bool)> {
    let text = |p: *const c_char| {
        if p.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
        }
    };
    (0..unsafe { (api.ggml_backend_dev_count)() })
        .map(|i| unsafe {
            let dev = (api.ggml_backend_dev_get)(i);
            (
                text((api.ggml_backend_dev_name)(dev)),
                text((api.ggml_backend_dev_description)(dev)),
                (api.ggml_backend_dev_type)(dev) == DEVICE_CPU,
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn a_shipped_cuda_runtime_comes_first() {
        let dir = std::env::temp_dir().join(format!("wubi-ai-cuda-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!cuda_runtime_dirs(&dir).contains(&dir));
        for runtime in ["cudart64_12.dll", "cudart64_13.dll"] {
            std::fs::write(dir.join(runtime), b"").unwrap();
            let dirs = cuda_runtime_dirs(&dir);
            assert_eq!(dirs.first(), Some(&dir));
            assert!(dirs.iter().all(|d| d == &dir
                || d.ends_with("bin")
                || (d.ends_with("bin/x64") && d.join("cudart64_13.dll").is_file())));
            std::fs::remove_file(dir.join(runtime)).unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    // Offsets printed by target/re/llama_sizes.c compiled against llama.h v1.1.1.
    #[test]
    fn model_params_match_the_c_layout() {
        assert_eq!(size_of::<ModelParams>(), 80);
        assert_eq!(offset_of!(ModelParams, n_gpu_layers), 16);
        assert_eq!(offset_of!(ModelParams, main_gpu), 32);
        assert_eq!(offset_of!(ModelParams, tensor_split), 40);
        assert_eq!(offset_of!(ModelParams, kv_overrides), 64);
        assert_eq!(offset_of!(ModelParams, vocab_only), 72);
        assert_eq!(offset_of!(ModelParams, load_mtp), 77);
    }

    #[test]
    fn context_params_match_the_c_layout() {
        assert_eq!(size_of::<ContextParams>(), 176);
        assert_eq!(offset_of!(ContextParams, n_batch), 4);
        assert_eq!(offset_of!(ContextParams, n_threads), 28);
        assert_eq!(offset_of!(ContextParams, n_threads_batch), 32);
        assert_eq!(offset_of!(ContextParams, flash_attn_type), 52);
        assert_eq!(offset_of!(ContextParams, cb_eval), 88);
        assert_eq!(offset_of!(ContextParams, type_k), 104);
        assert_eq!(offset_of!(ContextParams, moe_cache_size), 112);
        assert_eq!(offset_of!(ContextParams, abort_callback), 128);
        assert_eq!(offset_of!(ContextParams, embeddings), 144);
        assert_eq!(offset_of!(ContextParams, no_perf), 146);
        assert_eq!(offset_of!(ContextParams, kv_unified), 149);
        assert_eq!(offset_of!(ContextParams, samplers), 152);
        assert_eq!(offset_of!(ContextParams, ctx_other), 168);
        assert_eq!(size_of::<SamplerChainParams>(), 1);
    }

    #[test]
    fn missing_dlls_are_an_error_not_a_crash() {
        let err = load(Path::new(r"Z:\no\such\folder")).err().unwrap();
        assert!(err.contains("ggml-base.dll"), "{err}");
    }
}
