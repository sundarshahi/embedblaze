//! The tokenizer on any text: never a panic, and always <s> ... </s>, 2 to 512 ids, each in the vocabulary.
//! Needs the model files: EMBEDBLAZE_MODEL_DIR. Its corpus feeds build/tokenizer_diff.py (ids vs Hugging Face).
#![no_main]
use std::sync::OnceLock;

use embedblaze::{model_dir, tokenizer, Tokenizer};
use libfuzzer_sys::fuzz_target;

fn tok() -> &'static Tokenizer {
    static T: OnceLock<Tokenizer> = OnceLock::new();
    T.get_or_init(|| embedblaze::load_tokenizer(&model_dir()).expect("EMBEDBLAZE_MODEL_DIR"))
}

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else { return };
    for prefix in ["query: ", "passage: "] {
        let ids = tok().encode(&format!("{prefix}{text}"));
        assert!((2..=tokenizer::MAX_IDS).contains(&ids.len()));
        assert_eq!((ids[0], ids[ids.len() - 1]), (tokenizer::BOS, tokenizer::EOS));
        assert!(ids.iter().all(|&id| id <= 250_001));
    }
});
