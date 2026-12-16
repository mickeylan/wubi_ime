//! Qwen3 command prompting. Catalog/source strings are untrusted and must not
//! be allowed to terminate their user turn with tokenizer-recognised markers.

const IM_START: &str = "<|im_start|>";
const IM_END: &str = "<|im_end|>";
const QWEN_SPECIAL: [&str; 5] = [
    IM_START,
    IM_END,
    "<|endoftext|>",
    "<|object_ref_start|>",
    "<|object_ref_end|>",
];

/// Qwen3's non-thinking chat form. The empty think block suppresses reasoning
/// output while retaining the model's expected assistant prefix.
pub fn prompt(user: &str) -> Result<String, ()> {
    if QWEN_SPECIAL.iter().any(|marker| user.contains(marker)) {
        return Err(());
    }
    Ok(format!(
        "{IM_START}system\nYou are a helpful assistant. Follow the user's instruction and output only the requested result.{IM_END}\n{IM_START}user\n{user}{IM_END}\n{IM_START}assistant\n<think>\n\n</think>\n\n"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qwen3_prompt_disables_thinking() {
        let value = prompt("润色：你好").unwrap();
        assert!(value.ends_with("<|im_start|>assistant\n<think>\n\n</think>\n\n"));
        assert!(value.contains("<|im_start|>user\n润色：你好<|im_end|>"));
    }

    #[test]
    fn user_cannot_inject_qwen_turn_markers() {
        for marker in QWEN_SPECIAL {
            assert!(prompt(&format!("before {marker} after")).is_err());
        }
    }
}
