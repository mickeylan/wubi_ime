//! Hy-MT3 translation on top of the llama.cpp binding.
//!
//! One model and one context live for the whole process; requests are
//! serialised by the caller. The source text is never logged.

use std::ffi::{c_char, CString};
use std::path::Path;
use std::time::Instant;

use wubi_ai_proto::{is_mostly_chinese, Target};

use crate::llama::{Api, Ptr, Token, PROCESS_DECODE};

/// Context size in tokens: prompt plus translation.
const N_CTX: u32 = 8192;
const N_BATCH: u32 = 2048;
/// Hy-MT's documented `max_tokens`.
const MAX_NEW_TOKENS: usize = 4096;
/// Hy-MT's documented repetition penalty, applied before greedy picking so
/// the IME gets the same translation for the same selection every time.
const REPEAT_PENALTY: f32 = 1.05;
const PENALTY_LAST_N: i32 = 64;

/// Begin-of-sentence, user and assistant markers from the model's chat template.
const BOS: &str = "<｜hy_begin▁of▁sentence｜>";
const USER: &str = "<｜hy_User｜>";
const ASSISTANT: &str = "<｜hy_Assistant｜>";

#[derive(Debug)]
pub enum TranslateError {
    /// The prompt does not fit in the context.
    TooLong,
    /// Tokenising or decoding failed inside llama.cpp, or the deadline passed.
    Failed(String),
}

impl std::fmt::Display for TranslateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLong => f.write_str("text too long for the context"),
            Self::Failed(why) => write!(f, "translation failed: {why}"),
        }
    }
}

pub struct Translator {
    api: &'static Api,
    model: Ptr,
    ctx: Ptr,
    vocab: Ptr,
    sampler_vocab: i32,
}

// The raw pointers are only used by the thread that owns the Translator.
unsafe impl Send for Translator {}

impl Translator {
    /// Loads the GGUF file, offloading every layer to the GPU when one exists.
    pub fn load(api: &'static Api, model_path: &Path, gpu_layers: i32) -> Result<Self, String> {
        if !model_path.is_file() {
            return Err(format!("model file not found: {}", model_path.display()));
        }
        // llama.cpp takes UTF-8 and opens the file with _wfopen (ggml_fopen), so
        // any path works except one with unpaired UTF-16 surrogates.
        let path = model_path
            .to_str()
            .ok_or_else(|| format!("model path is not valid Unicode: {}", model_path.display()))?;
        let path = CString::new(path).map_err(|_| "bad model path".to_string())?;
        unsafe {
            let mut mp = (api.llama_model_default_params)();
            mp.n_gpu_layers = gpu_layers;
            let model = (api.llama_model_load_from_file)(path.as_ptr(), mp);
            if model.is_null() {
                return Err(format!("llama.cpp could not load {}", model_path.display()));
            }
            let mut cp = (api.llama_context_default_params)();
            cp.n_ctx = N_CTX;
            cp.n_batch = N_BATCH;
            let threads = std::thread::available_parallelism().map_or(4, |n| (n.get() / 2).max(1)) as i32;
            cp.n_threads = threads;
            cp.n_threads_batch = threads;
            let ctx = (api.llama_init_from_model)(model, cp);
            if ctx.is_null() {
                (api.llama_model_free)(model);
                return Err("llama.cpp could not create a context".into());
            }
            let vocab = (api.llama_model_get_vocab)(model);
            let sampler_vocab = (api.llama_vocab_n_tokens)(vocab);
            Ok(Self { api, model, ctx, vocab, sampler_vocab })
        }
    }

    /// Translates `text`; `deadline` bounds the whole call.
    pub fn translate(&mut self, target: &Target, text: &str, deadline: Instant) -> Result<String, TranslateError> {
        let prompt = chat_prompt(&user_message(target, text));
        let tokens = self.tokenize(&prompt)?;
        let n_ctx = unsafe { (self.api.llama_n_ctx)(self.ctx) } as usize;
        if tokens.len() + 16 > n_ctx {
            return Err(TranslateError::TooLong);
        }
        // A translation rarely needs more than a few times the source length.
        let budget = MAX_NEW_TOKENS.min(n_ctx - tokens.len()).min(tokens.len() * 4 + 64);
        self.generate(&tokens, budget, deadline)
    }

    fn tokenize(&self, text: &str) -> Result<Vec<Token>, TranslateError> {
        let api = self.api;
        let len = i32::try_from(text.len()).map_err(|_| TranslateError::TooLong)?;
        let mut tokens = vec![0; text.len() + 8];
        let mut n = unsafe {
            (api.llama_tokenize)(self.vocab, text.as_ptr() as *const c_char, len, tokens.as_mut_ptr(), tokens.len() as i32, false, true)
        };
        if n < 0 {
            if n == i32::MIN {
                return Err(TranslateError::TooLong);
            }
            tokens.resize((-n) as usize, 0);
            n = unsafe {
                (api.llama_tokenize)(self.vocab, text.as_ptr() as *const c_char, len, tokens.as_mut_ptr(), tokens.len() as i32, false, true)
            };
            if n < 0 {
                return Err(TranslateError::Failed("tokenize".into()));
            }
        }
        tokens.truncate(n as usize);
        Ok(tokens)
    }

    fn generate(&mut self, prompt: &[Token], budget: usize, deadline: Instant) -> Result<String, TranslateError> {
        let api = self.api;
        unsafe {
            (api.llama_memory_clear)((api.llama_get_memory)(self.ctx), true);
            let chain = Guard((api.llama_sampler_chain_init)((api.llama_sampler_chain_default_params)()), api.llama_sampler_free);
            (api.llama_sampler_chain_add)(chain.0, (api.llama_sampler_init_penalties)(self.sampler_vocab, PENALTY_LAST_N, REPEAT_PENALTY, 0.0, 0.0));
            (api.llama_sampler_chain_add)(chain.0, (api.llama_sampler_init_greedy)());
            let batch = Guard((api.llama_batch_ext_init)(self.ctx), api.llama_batch_ext_free);
            if batch.0.is_null() || chain.0.is_null() {
                return Err(TranslateError::Failed("allocation".into()));
            }

            let n_batch = ((api.llama_n_batch)(self.ctx) as usize).max(1);
            let mut pos = 0;
            for (i, chunk) in prompt.chunks(n_batch).enumerate() {
                let last = (i + 1) * n_batch >= prompt.len();
                self.decode(batch.0, chunk, pos, last)?;
                pos += chunk.len() as i32;
            }

            let mut out = Vec::new();
            let mut piece = [0 as c_char; 256];
            for _ in 0..budget {
                if Instant::now() >= deadline {
                    return Err(TranslateError::Failed("timed out".into()));
                }
                let token = (api.llama_sampler_sample)(chain.0, self.ctx, -1);
                if (api.llama_vocab_is_eog)(self.vocab, token) {
                    break;
                }
                let n = (api.llama_token_to_piece)(self.vocab, token, piece.as_mut_ptr(), piece.len() as i32, 0, false);
                if n > 0 {
                    out.extend(piece[..n as usize].iter().map(|&b| b as u8));
                }
                self.decode(batch.0, &[token], pos, true)?;
                pos += 1;
            }
            Ok(String::from_utf8_lossy(&out).trim().to_string())
        }
    }

    unsafe fn decode(&self, batch: Ptr, tokens: &[Token], pos0: i32, logits_last: bool) -> Result<(), TranslateError> {
        let api = self.api;
        unsafe {
            (api.llama_batch_ext_clear)(batch);
            for (i, &token) in tokens.iter().enumerate() {
                let idx = (api.llama_batch_ext_add_token)(batch, 0, token);
                if idx < 0 {
                    return Err(TranslateError::Failed(format!("batch add {idx}")));
                }
                let pos = pos0 + i as i32;
                (api.llama_batch_ext_set_pos)(batch, idx, &pos);
            }
            if logits_last {
                (api.llama_batch_ext_set_output_logits)(batch, tokens.len() as i32 - 1, true);
            }
            match (api.llama_process)(self.ctx, PROCESS_DECODE, batch) {
                0 => Ok(()),
                rc => Err(TranslateError::Failed(format!("decode returned {rc}"))),
            }
        }
    }
}

impl Drop for Translator {
    fn drop(&mut self) {
        unsafe {
            (self.api.llama_free)(self.ctx);
            (self.api.llama_model_free)(self.model);
        }
    }
}

struct Guard(Ptr, unsafe extern "C" fn(Ptr));

impl Drop for Guard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { (self.1)(self.0) }
        }
    }
}

/// The target language name for `target`, as Hy-MT's Chinese prompt expects.
pub fn target_language(target: &Target, text: &str) -> String {
    match target {
        Target::Lang(lang) => lang.clone(),
        Target::Auto if is_mostly_chinese(text) => "英语".into(),
        Target::Auto => "中文".into(),
    }
}

/// Hy-MT3's documented prompt for translations to or from Chinese.
pub fn user_message(target: &Target, text: &str) -> String {
    format!(
        "将以下文本翻译为{}，注意只需要输出翻译后的结果，不要额外解释：\n\n{}",
        target_language(target, text),
        text
    )
}

/// One user turn in the model's chat template, ready for the assistant reply.
pub fn chat_prompt(user: &str) -> String {
    format!("{BOS}{USER}{user}{ASSISTANT}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_target_flips_between_chinese_and_english() {
        assert_eq!(target_language(&Target::Auto, "今天天气很好"), "英语");
        assert_eq!(target_language(&Target::Auto, "It's on the house."), "中文");
        assert_eq!(target_language(&Target::Lang("日语".into()), "今天"), "日语");
    }

    #[test]
    fn prompt_follows_the_hy_mt_template() {
        let prompt = chat_prompt(&user_message(&Target::Auto, "你好"));
        assert_eq!(
            prompt,
            "<｜hy_begin▁of▁sentence｜><｜hy_User｜>将以下文本翻译为英语，注意只需要输出翻译后的结果，不要额外解释：\n\n你好<｜hy_Assistant｜>"
        );
    }
}
