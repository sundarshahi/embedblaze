//! JSON strings in (one per line on stdin), their ids out (one JSON array per line): the second reader for
//! build/tokenizer_diff.py. Needs EMBEDBLAZE_MODEL_DIR.
use std::io::{BufRead, Write};

fn main() {
    let tok = embedblaze::load_tokenizer(&embedblaze::model_dir()).expect("EMBEDBLAZE_MODEL_DIR");
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    for line in std::io::stdin().lock().lines() {
        let text: String = serde_json::from_str(&line.expect("stdin")).expect("a JSON string per line");
        writeln!(out, "{}", serde_json::to_string(&tok.encode(&text)).unwrap()).unwrap();
    }
}
