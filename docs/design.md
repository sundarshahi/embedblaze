# Design

embedblaze is built to sit beside an application on a shared server and give it meaning-based search without a
GPU, a Python runtime or a third-party API. Every choice below trades features for a small, predictable footprint.

## Architecture

```
            ┌──────────────── embedblaze (one process) ────────────────┐
 client ──► │ accept loop ─► connection thread (≤ MAX_CONNECTIONS)      │
            │                 head ─► token ─► length ─► queue place    │
            │                 body ─► JSON (≤ 64 texts) ─► tokenizer    │
            │                 per text: wait for a turn ─► engine ─► ◄──┼── body.onnx (ONNX Runtime)
            │                 answer, log line, metrics                 │   embeddings.bin (pread)
            └───────────────────────────────────────────────────────────┘   tokenizer.json (at start)
```

- **HTTP**: std only, no framework. One thread per connection, at most `EMBEDBLAZE_MAX_CONNECTIONS`; past that a
  helper thread answers 503. One request per connection (`Connection: close`). Deadlines on every read and write.
  `src/server.rs`.
- **Engine**: one ONNX Runtime session behind a lock, run one text at a time. `src/lib.rs`.
- **Tokenizer**: an own implementation of XLM-R's Unigram tokenizer. `src/tokenizer.rs`.
- **Model files**: `body.onnx` (the transformer, int8, 27 MB), `embeddings.bin` (the word-embedding table, int8,
  92 MB), `tokenizer.json` (16 MB). Built by `build/prepare_model.py` from intfloat's fp32 export at a pinned
  revision, pinned by SHA-256 in `src/lib.rs`, checked at every start.

## Queries first

The engine runs one text at a time. Each text takes a turn: between two texts, a waiting query goes before the next
passage text. So a query waits for at most the text in hand (~0.35 s for 512 tokens on one thread, usually far
less) plus the queries ahead of it, never for a whole passage batch. Once a passage has waited 250 ms since the last
passage text ended, it goes next, so a query storm slows a backfill but never stops it. Batches sent at the same time
take turns text by text.

Passage batches waiting for the engine hold places in their own queue, at most half of `EMBEDBLAZE_MAX_PENDING`, so
a backfill that sends many batches at once can't take every place and turn queries away. Between two texts of a
batch the server checks whether the client has hung up; if so, the rest of the batch is dropped.

## One text at a time

The model quantizes its activations per tensor at run time, so a text batched with others (and their padding) gets
a slightly different vector (cosine 0.9964 to itself alone). Batching also measured no faster on CPU (32 × 300
tokens: 3.66 s one by one, 3.73 s batched, 1 thread). So texts run one at a time: the same text always gets the
same vector, whatever it is sent with, and activations are bounded by one 512-token text.

## Memory: from ~450 MB to ~100 MB

The straightforward design (e5-small int8 as published, Hugging Face tokenizers) measured 390–450 MB. What changed,
each measured:

| Step | Effect |
|---|---|
| Tokenizer: own Unigram implementation over one string plus sorted offsets, vocabulary streamed from tokenizer.json | ~9 MB instead of ~400 MB (Hugging Face `tokenizers` builds a trie of hash maps) |
| Word-embedding table (250,037 × 384, 96 M of the 118 M parameters) cut out of the graph at build time and read row by row with `pread` | 0 MB resident instead of 96 MB int8 (or 384 MB once ONNX Runtime expands it to fp32); only the rows a text uses are read |
| One text per forward pass | no padding; activations bounded by one 512-token text (attention 12 × 512 × 512 floats) |
| ONNX Runtime: CPU arena off, memory pattern off, Extended (not All) graph optimizations, intra-op spinning off | All vs Extended: peak 110 vs 103 MiB at the same speed |
| Loading in sequence, files streamed through SHA-256, `malloc_trim` after each request (glibc) | the loading peaks don't stack: 78 MiB after load instead of 144 |
| macOS: `MallocLargeCache=0` (the server re-executes itself with it); Linux: the model files' and table rows' pages dropped from the page cache | backfill peak 188 → 98 MiB (macOS), cgroup peak 191 → 115 MiB (Linux) |

The Linux page cache is charged to the container: reading all 136 MB of model files at start put the cgroup at
191 MiB before the first request. The kernel could reclaim it, so it was never an OOM risk, but it hid the real
headroom. Pages are now dropped every 8 MiB while hashing, after ONNX Runtime has read body.onnx, and after each
text for the table (read without readahead). The image also sets glibc's malloc to two arenas, with blocks of 1 MB
or more mapped on their own so they go back to the kernel when freed.

## Quantization

intfloat's own `model_qint8_avx512_vnni.onnx` (weights per tensor) reached only cosine 0.987 on a 512-token English
text. `build/prepare_model.py` builds from intfloat's fp32 export instead: dynamic int8, weights per output channel,
MatMuls only, with the feed-forward down-projections of layers 3–5 kept fp32 (+5 MB).

| Variant, cosine vs fp32 on the 32 fixture texts | min | mean |
|---|---|---|
| intfloat qint8 (per tensor) | 0.9872 | 0.9962 |
| own, per channel, all MatMuls int8 | 0.9895 | 0.9964 |
| own, per channel, FFN-down fp32 in all 12 layers (+21 MB) | 0.9967 | 0.9988 |
| **own, per channel, FFN-down fp32 in layers 3–5 (+5 MB): shipped** | **0.9961** | **0.9983** |

Vocabulary trimming was evaluated and not built: with the table on disk it saves no memory, and removing tokens
changes how text is split, so vectors would drift from the reference.

## Tokenizer

`src/tokenizer.rs` reproduces transformers 5's XLM-R fast tokenizer, which rebuilds the pipeline from
tokenizer.json: special tokens split first; sentencepiece's precompiled nmt_nfkc charsmap per grapheme; whitespace
split; Metaspace `▁`; Unigram Viterbi with tokenizers' tie-breaking; unknown runs fused; `<s> … </s>` cut at 512.
It is not tokenizer.json's own pipeline (which keeps a trailing `▁` and collapses spaces differently):
transformers 5 and sentence-transformers both use the rebuilt one, and so does this.

Graphemes must be split exactly as tokenizers splits them, so `unicode-segmentation` is pinned to the version
tokenizers 0.23 ships (1.13.3): 1.14's Unicode 18 conjunct rule groups "no-break space + virama + consonant"
differently, and the differential test caught it (8 of 20,000 texts).

## Accuracy

- **Token ids**: 32 / 32 fixture texts identical to Hugging Face's fast tokenizer (transformers 5.27, tokenizers
  0.23.3), and 102,666 / 102,666 in the differential test (`build/tokenizer_diff.py`: 100,000 generated texts of
  mixed scripts, combining marks, zero-width and RTL characters, emoji sequences, odd whitespace, special tokens and
  512-token runs, plus the fuzzers' corpus).
- **Vectors** vs sentence-transformers e5-small fp32 on the 32 fixture texts (English, Nepali, Hindi, romanised
  Nepali, Spanish, French, German, Portuguese, Japanese, Chinese, Arabic, emoji, empty, control characters,
  full-width, two 512-token texts): cosine min 0.9961, mean 0.9983.
- **Retrieval**, an 18-query multilingual check (10 passages; en, ne, romanised ne, hi, es, fr, de;
  `build/eval_retrieval.py`): top-1 14/18, MRR 0.823. fp32 sentence-transformers: top-1 13/18, MRR 0.794 (int8
  noise, not a real gain). Both miss the same Nepali and romanised-Nepali queries: that is the model, not the
  quantization.

## Start-up

The server reads and checks the three model files and loads the model before it opens its port: about 0.34 s in
a container, 0.42 s from `docker run` to the first 200 ([benchmarks.md](benchmarks.md)). SHA-256 runs on the CPU's SHA instructions (x86-64 SHA-NI,
Armv8 SHA2) where present.

## Not built, on purpose

- **GPU, other models, batching on the engine**: each adds memory or changes vectors.
- **TLS, users, rate limits per caller**: the network and the application in front do these better.
- **Keep-alive**: one request per connection keeps every connection's memory and deadline simple; the callers are
  on the same host or network.
