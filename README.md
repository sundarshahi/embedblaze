# embedblaze

Our private text-embedding service for meaning-based search: **multilingual-e5-small** (intfloat, MIT), int8, on
ONNX Runtime, CPU only, in **about 100 MB of memory** under load (measured max 98–100 MiB resident on macOS; 115 MiB
cgroup peak in a Linux container over a 100-batch backfill). Rust, std-only HTTP server in ocrblaze's pattern:
bearer token or nothing starts, bounded queue, no network at run time, the model pinned by SHA-256 and checked at
every start, and no text or vector ever logged.

Status: 0.1.0, private (not published). Licence of this code: Apache-2.0. Model: MIT (intfloat/multilingual-e5-small).

## HTTP contract

| | |
|---|---|
| `POST /v1/embed` | header `Authorization: Bearer <token>`, body `{"kind":"query"\|"passage","texts":["..."]}` |
| | 1–64 texts, each at most 8,000 characters (Unicode), body at most 512 KB (524,288 bytes) |
| 200 | `{"model":"<model_key>","dims":384,"vectors":[[...384 floats...], ...]}`, in input order, L2-normalized |
| 400 | `{"code":"bad_json"}` (not JSON, wrong types, a repeated key), `bad_kind`, `no_texts`, `too_many_texts`, `text_too_long` |
| 401 | `{"code":"unauthorized"}` (missing or wrong token; checked before the body is read) |
| 413 | `{"code":"body_too_large"}` (from Content-Length, before the body is read) |
| 503 | `{"code":"busy"}`: too many connections, the queue full, or no turn within EMBEDBLAZE_QUEUE_WAIT_S. Retry later |
| `GET /health` | 200 `{"model":"<model_key>","dims":384}`, no token needed, no text |

`model_key` = `multilingual-e5-small-int8@` + the first 12 hex digits of the SHA-256 of the model file the server
loads (body.onnx): today `multilingual-e5-small-int8@03e0c802214a`. Store it beside every vector; a new key means
re-embed. The prefix `query: ` (kind=query) or `passage: ` (kind=passage) is added by the server; send raw text.
Texts over 512 tokens are cut at 512 (the model's limit).

Outside the contract, for completeness: 404 `not_found`, 405 `method_not_allowed`, 411 `length_required` (no
Content-Length, or chunked), 431 `headers_too_large`, 400 `bad_request` (malformed HTTP), 500 `internal`. Every answer
is `Connection: close`, `Cache-Control: no-store`.

```sh
curl -s -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"kind":"query","texts":["बिदा कसरी लिने?"]}' localhost:8869/v1/embed
```

## Settings (environment)

| Variable | Default | |
|---|---|---|
| `EMBEDBLAZE_TOKEN` | none | **required**, 32+ characters, no spaces (`openssl rand -hex 32`). Otherwise the process exits 1 before loading anything |
| `EMBEDBLAZE_BIND` | `127.0.0.1:8869` | the image sets `0.0.0.0:8869` |
| `EMBEDBLAZE_THREADS` | `1` | ONNX Runtime threads inside an operator. 2 nearly halves passage time; 1 is kinder to a shared box |
| `EMBEDBLAZE_MODEL_DIR` | `/opt/embedblaze/models` | body.onnx, embeddings.bin, tokenizer.json |
| `EMBEDBLAZE_MAX_CONNECTIONS` | `16` | open connections; more are answered 503 busy at once |
| `EMBEDBLAZE_MAX_PENDING` | `8` | requests holding a body (≤ 512 KB each) waiting for or in the engine; more: 503 busy |
| `EMBEDBLAZE_QUEUE_WAIT_S` | `30` | longest wait for the engine before 503 busy |
| `EMBEDBLAZE_HEADER_TIMEOUT_S` / `_BODY_TIMEOUT_S` / `_IO_TIMEOUT_S` | `5` / `10` / `10` | total time for the headers, for the body, per write. Slow clients are dropped |

Flags: `--health` (exit 0 if the local server answers 200; the image's HEALTHCHECK), `--bench` (latency and memory,
one JSON line), `--memory-peak` (the container's cgroup peak), `--version`, `--help`.

Each request writes one JSON line to stderr: route, status, number of texts, total characters, tokens, queue and
inference ms. Never the texts, the vectors or the token. Panics are logged by source line only.

## Deploy

```sh
docker build -t embedblaze .        # downloads the pinned model (~470 MB fp32 source), builds the int8 files, checks SHA-256s
TOKEN=$(openssl rand -hex 32)       # give the same value to the Rails apps
docker run -d --name embedblaze --restart unless-stopped --read-only --cap-drop ALL \
  --security-opt no-new-privileges --memory 192m --memory-swap 192m \
  -p 127.0.0.1:8869:8869 -e EMBEDBLAZE_TOKEN="$TOKEN" embedblaze
```

The image is distroless, non-root (10001), writes nothing, needs no network (put it on the private network only;
the token is the second lock). Image 179 MB (model files 136 MB). Memory limit **192m**: the measured cgroup peak over a
100-batch backfill is 115 MiB (77 MiB of it after start), leaving ~75 MiB of room.

## Numbers (measured 2026-12-10, Apple M2 Pro, macOS, this repo's release build)

**Quality** vs the reference, sentence-transformers e5-small fp32, per text, on the 32 fixture texts (English,
Devanagari Nepali, Hindi, romanised Nepali, Spanish, French, German, Portuguese, Japanese, Chinese, Arabic, emoji,
empty and whitespace-only, control characters, full-width, two 512-token texts): cosine **min 0.9961, mean 0.9983**.
Token ids: **32 / 32 identical** to Hugging Face's fast tokenizer (transformers 5.27, tokenizers 0.23).

**Memory** (resident set; short runs on 0.1.0, before the fixes under "Sustained backfill"):

| | threads 1 | threads 2 |
|---|---|---|
| idle, after start | 80 MiB | 74 MiB |
| under load: 4 clients at once, 20 × 64-passage batches (~300 tokens each) + 200 queries, all 200s | max **98 MiB** (median 84) | max **100 MiB** (median 95) |
| `--bench` process peak, incl. 64 × 512-token texts (the worst case; varies run to run) | 103–119 MiB | 124 MiB |

**Sustained backfill** (100 batches × 32 passages of 10–400 mixed English/Nepali words, i.e. every length up to the
512-token cap; threads 1; one client, as a Rails backfill sends them):

| | before (0.1.0, e6f500b) | now |
|---|---|---|
| macOS, resident max / median (`ps` every 0.25 s) | 188 / 158 MiB | **98 / 77 MiB** |
| macOS, `time -l` maximum resident | 188 MiB | 99 MiB |
| macOS, wall time | 436 s | 522 s (+20%: see below) |
| Linux container, 192m limit: cgroup `memory.peak` (resident + page cache charged to it) | 191 MiB, reached at start | **115 MiB** (77 MiB after start) |
| Linux container: usage without inactive cache (`stats`, every 2 s), max / median | 139 / 120 MiB | **109 / 86 MiB** |
| Linux container, wall time | 470 s | 478 s |

Container: this image built with Kiri, linux/arm64, `--read-only --cap-drop ALL --memory 192m --memory-swap 192m`;
never OOM-killed. Earlier, 4 clients each sending two 64-text batches of ~450 tokens at once: of the 8 requests 4
were answered and 4 got 503 busy after waiting EMBEDBLAZE_QUEUE_WAIT_S (30 s), the queue holding as designed.

What the 0.1.0 numbers missed, and the fixes:
- **macOS** keeps freed large blocks (each text length frees blocks of its own sizes) in a cache: ~85 MB of
  "Malloc Large (empty)" in `vmmap` after a few batches. The server now starts itself again with
  `MallocLargeCache=0` (macOS only; `malloc_zone_pressure_relief` after each text did not help). Cost: +20% time on
  macOS, which is only for development. Linux already returns blocks of 1 MB or more to the kernel when freed
  (the image's `MALLOC_MMAP_THRESHOLD_`), so Linux speed is unchanged.
- **Linux page cache** is charged to the container: reading all 136 MB of model files at start (to check their
  SHA-256) put the cgroup at 191 MiB of 192 before the first request, and every row read from embeddings.bin stayed
  cached. Now pages are dropped every 8 MiB while hashing, after ONNX Runtime has read body.onnx, and after each
  text for the table (read without readahead). The kernel could reclaim that cache, so it was never an OOM risk,
  but it left no visible headroom and made `memory.peak` useless as an alarm.

**Latency** (`--bench`, inside the process):

| | threads 1 | threads 2 |
|---|---|---|
| 1 query, p50 / p95 | 4.2 / 5.3 ms | 3.6 / 4.2 ms |
| 32 passages × ~300 tokens (9,888 tokens), p50 / p95 | 4.31 / 4.42 s | 2.40 / 2.42 s |

So a 300-token passage takes ~135 ms on 1 thread, ~75 ms on 2 (about 13 passages a second); 23k chunks ≈ 30 min on
2 threads. The largest request the contract allows (64 texts of 512 tokens) takes ~22 s on 1 thread: give clients a 60 s read
timeout, and keep interactive calls to a few texts. Tokenizing is not the cost (64 × 8,000-character texts: reading, parsing and tokenizing took ~60 ms in all).
Start-up (SHA-256 checks included) under 1 s. Linux/x86 numbers will differ; the CI image job records the
cgroup peak.

## How the memory got from ~450 MB to ~100 MB

The research design (e5-small int8 as published, HF tokenizers) measured 390–450 MB. What changed, each measured:

| Step | Effect |
|---|---|
| Tokenizer: own Unigram implementation over one string + sorted offsets, vocabulary streamed from tokenizer.json | ~9 MB instead of ~400 MB (HF `tokenizers` builds a trie of hash maps) |
| Word-embedding table (250,037 × 384, 96 M of the 118 M parameters) cut out of the graph at build time and read row by row with `pread` | 0 MB resident instead of 96 MB int8 (or 384 MB when ONNX Runtime expands it to fp32); only rows a text uses are read, through the page cache |
| One text per forward pass | no padding; activations bounded by one 512-token text (attention 12 × 512 × 512 floats); see "Batching" |
| ONNX Runtime: CPU arena off, memory pattern off, Extended (not All) graph optimizations, intra-op spinning off | All vs Extended: peak 110 vs 103 MiB at the same speed; prepacking off was slower (6.0 vs 4.3 s) with no memory gain, so it stays on |
| Loading in sequence (ONNX Runtime, then tokenizer, then table), files streamed through SHA-256, `malloc_trim` after each request (glibc) | the loading peaks don't stack: 78 MiB after load instead of 144 |
| macOS: `MallocLargeCache=0`; Linux: model files' and table rows' pages dropped from the page cache | backfill peak 188 → 98 MiB (macOS), cgroup peak 191 → 115 MiB (Linux); see "Sustained backfill" |

**Vocabulary trimming** (Ushio et al. 2023) was evaluated and not built: with the table on disk it would save 0 MB
of memory, and removing tokens changes how text is split, so vectors would drift from the reference for every text
that uses a removed token. A static (model2vec-style) fallback was not needed either.

**Quantization.** intfloat's own `model_qint8_avx512_vnni.onnx` (per-tensor weights) reached only cosine 0.987 on the
512-token English text. Built here instead from intfloat's fp32 export (build/prepare_model.py): dynamic int8,
weights per output channel, MatMuls only, with the feed-forward down-projections of layers 3–5 kept fp32 (+5 MB).
Measured on the fixture (min / mean cosine vs fp32):

| Variant | min | mean |
|---|---|---|
| intfloat qint8 (per tensor) | 0.9872 | 0.9962 |
| own, per channel, all MatMuls int8 | 0.9895 | 0.9964 |
| own, per channel, FFN-down fp32 in all 12 layers (+21 MB) | 0.9967 | 0.9988 |
| **own, per channel, FFN-down fp32 in layers 3–5 (+5 MB): shipped** | **0.9961** | **0.9983** |
| word table fp32 / fp16 / int8 per row / int8 per tensor (on the shipped body) | 0.9961 / 0.9961 / 0.9957 / 0.9961 | all 0.9982–0.9983 |

**Retrieval** on the 18-query multilingual check (10 passages; en, ne, romanised ne, hi, es, fr, de):
embedblaze **top-1 14/18, MRR 0.823**; fp32 sentence-transformers top-1 13/18, MRR 0.794 (int8 noise, not a real
gain). Both miss the same Nepali and romanised-Nepali queries: that is the model, not the quantization.

**Batching.** The model quantizes its activations per tensor at run time, so a text batched with others and their
padding gets a different vector (cosine 0.9964 to itself alone), and batching measured no faster on CPU (32 × 300
tokens: 3.66 s one by one vs 3.73 s batched, threads 1). So texts run one at a time: the same text always gets the
same vector, whatever it is sent with.

## Tokenizer parity

`src/tokenizer.rs` reproduces transformers 5's XLM-R fast tokenizer (which rebuilds the pipeline from tokenizer.json:
special tokens split first; sentencepiece's precompiled nmt_nfkc charsmap per grapheme; whitespace split; Metaspace
`▁`; Unigram Viterbi with tokenizers' tie-breaking; unknown runs fused; `<s> … </s>` cut at 512). Note it is not
tokenizer.json's own pipeline (which keeps a trailing `▁` and collapses spaces differently): transformers 5 and
sentence-transformers both use the rebuilt one, and so does this.

## Models and tests

The three files come from the Dockerfile's `models` stage (pinned downloads, outputs checked against the SHA-256s
that `src/lib.rs` also pins):

```sh
docker build --target models --output type=local,dest=../embedblaze-models .     # outside this repo
export EMBEDBLAZE_MODEL_DIR=$PWD/../embedblaze-models CARGO_TARGET_DIR=...        # keep target/ outside too
cargo test --release
```

Tests: unit (token compare, request validation, special-token split); `tests/parity.rs` (ids vs Hugging Face for
every fixture text, vectors vs fp32 cosine ≥ 0.99, same vector alone or in a list); `tests/server.rs` (health,
auth, every contract error code, the 512 KB limit before reading, input order and normalization, connection and
queue limits answering 503, refusing to start without a strong token, logs holding no text, a changed model file
refused). `tests/fixtures/parity.json` was made once by `build/make_fixture.py` (transformers 5.27,
sentence-transformers, torch, model revision 614241f6).

CI (`.github/workflows/ci.yml`): fmt, clippy `-D warnings` on both feature sets, unit tests; the full suite with the
model files from the `models` stage; the image built and run read-only, no capabilities, 192 MB limit, checked to
refuse a start without a token and to answer a 64-text batch under 160 MiB peak.

macOS builds: build.rs links clang's compiler-rt (ONNX Runtime's CoreML checks), as ocrblaze does.
