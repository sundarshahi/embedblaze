//! embedblaze: multilingual-e5-small (int8) text embeddings. The engine half; the HTTP server is src/server.rs.
//!
//! Memory: build/prepare_model.py splits the model into the transformer (body.onnx, 27 MB, run by ONNX Runtime)
//! and the 250,037 x 384 int8 word-embedding table (embeddings.bin, 92 MB), which is read row by row with pread and
//! never held in the process: only the rows a text uses are read, through the page cache.
//!
//! One text per forward pass: the model quantizes its activations per tensor at run time, so a text batched with
//! others (and their padding) gets a slightly different vector (cosine 0.996 to itself alone), and on CPU batching
//! measured no faster (32 x 300 tokens: 3.66 s one by one, 3.73 s batched).
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use ort::session::{builder::GraphOptimizationLevel, Session};
use ort::value::Tensor;
use sha2::{Digest, Sha256};

pub mod server;
pub mod tokenizer;
pub use tokenizer::Tokenizer;

pub const DIMS: usize = 384;
/// SHA-256 of intfloat/multilingual-e5-small's onnx/model.onnx (fp32, revision 614241f6), which
/// build/prepare_model.py turns into body.onnx and embeddings.bin.
pub const SOURCE_SHA256: &str = "ca456c06b3a9505ddfd9131408916dd79290368331e7d76bb621f1cba6bc8665";
/// The files the server loads, pinned: it refuses to start on anything else.
pub const FILES: [(&str, &str); 3] = [
    ("body.onnx", "03e0c802214a8b11a74df2fdc689db4ad3ff489d7ddec2fb2e63d6fd3484f423"),
    ("embeddings.bin", "fa4fa71dd8bbbdb1767eff1f6e50b0deb5b013f9d812332a3eadd2cabd259a0e"),
    ("tokenizer.json", "0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39"),
];

/// The pins of 0.1.0 to 0.3.x, whose key came from body.onnx alone. Kept, so that the vectors stored with it stay
/// valid while these files are served.
const KEYED_BY_BODY: [&str; 3] = [
    "03e0c802214a8b11a74df2fdc689db4ad3ff489d7ddec2fb2e63d6fd3484f423",
    "fa4fa71dd8bbbdb1767eff1f6e50b0deb5b013f9d812332a3eadd2cabd259a0e",
    "0b44a9d7b51c3c62626640cda0e2c2f70fdacdc25bbbd68038369d14ebdf4c39",
];

/// "multilingual-e5-small-int8@" + 12 hex digits that change with any of the three pinned files: a new tokenizer
/// or word table changes the vectors as much as a new body does. For the files of 0.1.0 to 0.3.x, the first 12 of
/// body.onnx's SHA-256 (the key those versions served); for any other, the first 12 of the SHA-256 of the three
/// pins in FILES order.
pub fn model_key() -> String {
    key_of(&FILES)
}

fn key_of(files: &[(&str, &str); 3]) -> String {
    if files.iter().map(|(_, h)| *h).eq(KEYED_BY_BODY) {
        return format!("multilingual-e5-small-int8@{}", &files[0].1[..12]);
    }
    let mut all = Sha256::new();
    for (_, h) in files {
        all.update(h.as_bytes());
    }
    let hex: String = all.finalize().iter().map(|b| format!("{b:02x}")).collect();
    format!("multilingual-e5-small-int8@{}", &hex[..12])
}

/// EMBEDBLAZE_MODEL_DIR, default /opt/embedblaze/models (the image).
pub fn model_dir() -> PathBuf {
    std::env::var_os("EMBEDBLAZE_MODEL_DIR").map_or_else(|| "/opt/embedblaze/models".into(), PathBuf::from)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Query,
    Passage,
}
impl Kind {
    pub fn prefix(self) -> &'static str {
        match self {
            Kind::Query => "query: ",
            Kind::Passage => "passage: ",
        }
    }
}

fn pin(name: &str) -> &'static str {
    FILES.iter().find(|(n, _)| *n == name).map_or("", |(_, h)| *h)
}

fn check_sha(name: &str, got: &[u8], want: &str) -> Result<(), String> {
    let hex: String = got.iter().map(|b| format!("{b:02x}")).collect();
    if hex != want {
        return Err(format!("{name}: SHA-256 {hex}, expected {want}"));
    }
    Ok(())
}

/// Reads through a file, hashing what is read.
/// The file's pages leave the page cache every 8 MiB: in a container they count against the memory limit, and a
/// fresh start that read all 136 MB of model files at once peaked at 191 MiB of a 192 MiB limit (measured).
struct Hashing(File, Sha256, usize);
impl std::io::Read for Hashing {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.read(buf)?;
        self.1.update(&buf[..n]);
        self.2 += n;
        if self.2 >= 8 << 20 || n == 0 {
            drop_cache(&self.0);
            self.2 = 0;
        }
        Ok(n)
    }
}

/// Opens `name` in `dir` for reading through `use_it`, then checks everything read against the pinned SHA-256.
fn read_pinned<T>(dir: &Path, name: &str, use_it: impl FnOnce(&mut Hashing) -> Result<T, String>) -> Result<T, String> {
    let file =
        File::open(dir.join(name)).map_err(|e| format!("{}: {e} (EMBEDBLAZE_MODEL_DIR)", dir.join(name).display()))?;
    let mut r = Hashing(file, Sha256::new(), 0);
    let value = use_it(&mut r)?;
    std::io::copy(&mut r, &mut std::io::sink()).map_err(|e| format!("{name}: {e}"))?;
    check_sha(name, &r.1.finalize(), pin(name))?;
    drop_cache(&r.0);
    Ok(value)
}

pub fn load_tokenizer(dir: &Path) -> Result<Tokenizer, String> {
    read_pinned(dir, "tokenizer.json", |r| Tokenizer::from_reader(std::io::BufReader::new(r)))
}

/// The int8 word-embedding table on disk: b"EBZ1", rows, dims, zero point (u32 LE), scale (f32 LE), the rows.
struct Table {
    file: File,
    rows: u32,
    zp: i32,
    scale: f32,
}
const TABLE_HEADER: u64 = 20;

impl Table {
    fn open(dir: &Path) -> Result<Table, String> {
        let name = "embeddings.bin";
        let file = read_pinned(dir, name, |r| r.0.try_clone().map_err(|e| format!("{name}: {e}")))?;
        #[cfg(target_os = "linux")]
        unsafe {
            use std::os::fd::AsRawFd;
            libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_RANDOM);
            // one 384-byte row: no readahead
        }
        let mut head = [0u8; TABLE_HEADER as usize];
        file.read_exact_at(&mut head, 0).map_err(|e| format!("{name}: {e}"))?;
        let word = |i: usize| u32::from_le_bytes(head[i..i + 4].try_into().unwrap());
        if &head[..4] != b"EBZ1" || word(8) as usize != DIMS {
            return Err(format!("{name}: not an embedblaze table"));
        }
        Ok(Table { rows: word(4), zp: word(12) as i32, scale: f32::from_bits(word(16)), file })
    }

    /// Row `id`, dequantized as DequantizeLinear does: (q - zero_point) * scale.
    fn row(&self, id: u32, out: &mut [f32], raw: &mut [u8; DIMS]) -> std::io::Result<()> {
        let id = if id < self.rows { id } else { tokenizer::UNK };
        self.file.read_exact_at(raw, TABLE_HEADER + id as u64 * DIMS as u64)?;
        for (o, &q) in out.iter_mut().zip(raw.iter()) {
            *o = (q as i32 - self.zp) as f32 * self.scale;
        }
        Ok(())
    }
}

/// The file's pages are no longer needed in the page cache (Linux; they count against a container's limit).
fn drop_cache(_f: &File) {
    #[cfg(target_os = "linux")]
    unsafe {
        use std::os::fd::AsRawFd;
        libc::posix_fadvise(_f.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED);
    }
}

/// Hands freed heap back to the OS (glibc keeps it otherwise).
pub fn trim() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    unsafe {
        libc::malloc_trim(0);
    }
}

/// ONNX Runtime's one environment per process.
fn environment() -> Result<&'static ort::environment::Environment, String> {
    static ENV: OnceLock<Result<ort::environment::Environment, String>> = OnceLock::new();
    ENV.get_or_init(|| ort::init().with_telemetry(false).build().map_err(|e| format!("onnx runtime: {e}")))
        .as_ref()
        .map_err(Clone::clone)
}

pub struct Engine {
    pub tok: Tokenizer,
    session: Mutex<Session>,
    table: Table,
}

impl Engine {
    /// Loads and checks the three files in `dir`; ONNX Runtime runs one operator at a time on `threads` threads.
    pub fn load(dir: &Path, threads: usize) -> Result<Engine, String> {
        // one after the other, so their loading peaks don't add up: ONNX Runtime first, the largest.
        // body.onnx is hashed before ONNX Runtime parses it, and loaded from the same open file (Linux), so nothing
        // swapped in after the check is loaded.
        let body = read_pinned(dir, "body.onnx", |r| r.0.try_clone().map_err(|e| format!("body.onnx: {e}")))?;
        #[cfg(target_os = "linux")]
        let body_path = PathBuf::from(format!("/proc/self/fd/{}", std::os::fd::AsRawFd::as_raw_fd(&body)));
        #[cfg(not(target_os = "linux"))]
        let body_path = dir.join("body.onnx");
        let err = |e: ort::Error| format!("onnx runtime: {e}");
        let session = Session::builder(environment()?)
            .map_err(err)?
            // Extended, not All: same speed here, ~10-20 MB less resident (measured: docs/design.md, "Memory")
            .with_optimization_level(GraphOptimizationLevel::Level2)
            .map_err(|e| err(e.into()))?
            .with_intra_threads(threads.max(1))
            .map_err(|e| err(e.into()))?
            .with_inter_threads(1)
            .map_err(|e| err(e.into()))?
            .with_intra_op_spinning(false)
            .map_err(|e| err(e.into()))?
            .with_memory_pattern(false)
            .map_err(|e| err(e.into()))?
            .with_execution_providers([ort::ep::CPU::default().with_arena_allocator(false).build()])
            .map_err(|e| err(e.into()))?
            .commit_from_file(body_path)
            .map_err(err)?;
        drop_cache(&body);
        drop(body);
        trim();
        let tok = load_tokenizer(dir)?;
        trim();
        let table = Table::open(dir)?;
        Ok(Engine { tok, session: Mutex::new(session), table })
    }

    /// `kind`'s prefix + each text, tokenized.
    pub fn encode(&self, kind: Kind, texts: &[String]) -> Vec<Vec<u32>> {
        texts.iter().map(|t| self.tok.encode(&format!("{}{t}", kind.prefix()))).collect()
    }

    pub fn embed(&self, kind: Kind, texts: &[String]) -> Result<Vec<Vec<f32>>, String> {
        self.run(&self.encode(kind, texts))
    }

    /// Mean-pooled, L2-normalized vectors, in input order.
    pub fn run(&self, ids: &[Vec<u32>]) -> Result<Vec<Vec<f32>>, String> {
        let out = ids.iter().map(|ids| self.run_one(ids)).collect();
        trim();
        out
    }

    /// One text's vector. The table rows' pages leave the page cache after each text, so it never holds more than
    /// one text's (<= 2 MB).
    pub fn run_one(&self, ids: &[u32]) -> Result<Vec<f32>, String> {
        let mut session = self.session.lock().unwrap_or_else(|e| e.into_inner());
        let v = self.forward(&mut session, ids);
        drop_cache(&self.table.file);
        v
    }

    fn forward(&self, session: &mut Session, ids: &[u32]) -> Result<Vec<f32>, String> {
        let n = ids.len();
        if n == 0 || n > tokenizer::MAX_IDS {
            return Err(format!("{n} ids: 1 to {} expected", tokenizer::MAX_IDS));
        }
        let mut words = vec![0f32; n * DIMS];
        let mut raw = [0u8; DIMS];
        for (id, row) in ids.iter().zip(words.as_chunks_mut::<DIMS>().0) {
            self.table.row(*id, row, &mut raw).map_err(|e| format!("embeddings.bin: {e}"))?;
        }
        let err = |e: ort::Error| format!("onnx runtime: {e}");
        let inputs = ort::inputs![
            "attention_mask" => Tensor::from_array(([1, n], vec![1i64; n])).map_err(err)?,
            "token_type_ids" => Tensor::from_array(([1, n], vec![0i64; n])).map_err(err)?,
            "word_embeds" => Tensor::from_array(([1, n, DIMS], words)).map_err(err)?,
        ];
        let outputs = session.run(inputs).map_err(err)?;
        let (_, hidden) = outputs[0].try_extract_tensor::<f32>().map_err(err)?;
        let mut v = vec![0f32; DIMS];
        for h in hidden.as_chunks::<DIMS>().0 {
            v.iter_mut().zip(h).for_each(|(a, h)| *a += h);
        }
        v.iter_mut().for_each(|a| *a /= n as f32);
        let norm = v.iter().map(|a| a * a).sum::<f32>().sqrt().max(1e-12);
        v.iter_mut().for_each(|a| *a /= norm);
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_key_follows_every_pinned_file() {
        // The key stored vectors carry today: it must not move while these files are served.
        assert_eq!(model_key(), "multilingual-e5-small-int8@03e0c802214a");
        for i in 0..3 {
            let mut other = FILES;
            other[i].1 = "0000000000000000000000000000000000000000000000000000000000000000";
            assert_ne!(key_of(&other), model_key(), "{} changed, the key did not", FILES[i].0);
        }
    }
}
