//! The request parsers on any bytes: the head (request line, headers, 431), the POST checks (token, length, no
//! chunked), the JSON body (contract codes). Never a panic; what passes keeps the contract's limits.
#![no_main]
use embedblaze::server::{embed_length, parse_embed, parse_head, MAX_BODY, MAX_CHARS, MAX_HEAD, MAX_TEXTS};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    if let Ok(Some((head, at))) = parse_head(data) {
        assert!(at <= data.len() && at <= MAX_HEAD + 4);
        if let Ok(n) = embed_length(&head, b"0123456789abcdef0123456789abcdef") {
            assert!(n <= MAX_BODY);
        }
    }
    if let Ok((_, texts)) = parse_embed(data) {
        assert!((1..=MAX_TEXTS).contains(&texts.len()));
        assert!(texts.iter().all(|t| t.chars().count() <= MAX_CHARS));
    }
});
