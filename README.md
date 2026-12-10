# embedblaze

A small, self-hosted text-embedding server: **multilingual-e5-small** (intfloat, MIT; 384 dimensions, 100 languages)
in int8 on ONNX Runtime, CPU only, in **about 100 MB of memory**. Rust, std-only HTTP, a distroless image for
linux/arm64 and linux/amd64 that runs non-root, read-only and without network.

It is built to sit beside an application on a shared server, for meaning-based search:
- **small and bounded:** ~80 MiB after start, a measured container peak of 111–122 MiB under every load scenario
  below and 148 MiB under a deliberate memory attack, in a 192 MiB limit; every queue and connection is bounded,
  so memory stays flat under overload;
- **fair:** one text runs at a time and a waiting `kind=query` goes before the next passage text, so a search stays
  fast while a backfill runs;
- **exact:** the tokenizer gives the same ids as Hugging Face's for every text tested (102,666 generated and fuzzed
  texts), and vectors are within cosine 0.996 of the fp32 reference;
- **careful:** a bearer token or it doesn't start, the model pinned by SHA-256 and checked at every start, no text,
  vector or token ever logged, graceful stop on SIGTERM.

Status: 0.2.0 (CHANGELOG.md). Licence: Apache-2.0 (LICENSE, NOTICE). An independent project, not affiliated with
the model's authors.

## Quick start

```sh
docker build -t embedblaze .        # downloads the pinned model (~470 MB fp32 source), builds the int8 files, checks SHA-256s
TOKEN=$(openssl rand -hex 32)       # give the same value to the callers
docker run -d --name embedblaze --restart unless-stopped --read-only --cap-drop ALL \
  --security-opt no-new-privileges --memory 192m --memory-swap 192m --cpus 1 --stop-timeout 25 \
  -p 127.0.0.1:8869:8869 -e EMBEDBLAZE_TOKEN="$TOKEN" embedblaze
curl -s localhost:8869/health       # {"status":"ready","model":"multilingual-e5-small-int8@03e0c802214a","dims":384}
curl -s -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"kind":"query","texts":["how do I take time off?"]}' localhost:8869/v1/embed
```

Put it on a private network only; the token is the second lock. The image is 179 MB (model files 136 MB).

## HTTP contract

| | |
|---|---|
| `POST /v1/embed` | header `Authorization: Bearer <token>`, body `{"kind":"query"\|"passage","texts":["..."]}` |
| | 1–64 texts, each at most 8,000 characters (Unicode), body at most 512 KB (524,288 bytes) |
| 200 | `{"model":"<model_key>","dims":384,"vectors":[[...384 floats...], ...]}`, in input order, L2-normalized |
| 400 | `{"code":"bad_json"}` (not JSON, not UTF-8, a lone surrogate, wrong types, a repeated key), `bad_kind`, `no_texts`, `too_many_texts`, `text_too_long` |
| 401 | `{"code":"unauthorized"}` (missing or wrong token; checked before the body is read) |
| 413 | `{"code":"body_too_large"}` (from Content-Length, before the body is read) |
| 503 | `{"code":"busy"}`: too many connections, too many requests waiting, or no turn on the engine within `EMBEDBLAZE_QUEUE_WAIT_S`. Retry later, or fall back |
| 500 | `{"code":"internal"}`: an engine error or a bug; the server carries on |
| `GET /health` | 200 `{"status":"ready","model":"<model_key>","dims":384}`, no token |
| `GET /metrics` | Prometheus text (below), no token |

`model_key` = `multilingual-e5-small-int8@` + the first 12 hex digits of the SHA-256 of the model file the server
loads (body.onnx): today `multilingual-e5-small-int8@03e0c802214a`. Store it beside every vector; a new key means
re-embed. The prefix `query: ` (kind=query) or `passage: ` (kind=passage) is added by the server; send raw text.

Also: 404 `not_found`, 405 `method_not_allowed`, 411 `length_required` (no Content-Length, or chunked: chunked
bodies are refused, not supported), 431 `headers_too_large` (head over 8 KB), 400 `bad_request` (malformed HTTP).
One request per connection: every answer is `Connection: close`, `Cache-Control: no-store`.

**Texts over 512 tokens are cut at 512** (the model's limit; `<s>`, the 3 ids of the prefix and `</s>` included),
and nothing after the cut changes the vector. Keep chunks under it. Measured with this tokenizer (`passage: `
prefix included):

| 800 characters of | ids |
|---|---|
| English prose | 197 |
| Nepali (Devanagari) prose | 201 |
| Hindi (Devanagari) prose | 216 |
| romanised Nepali | 219 |
| invoice-style codes (`INV-2024-00123 ...`) | 344 |
| emoji | 512 (cut) |

So 800-character chunks of prose use well under half the window; only code- or symbol-dense text gets near it.

## Settings (environment)

| Variable | Default | |
|---|---|---|
| `EMBEDBLAZE_TOKEN` | none | **required**, 32+ characters, no spaces (`openssl rand -hex 32`). Otherwise the process exits 1 before loading anything |
| `EMBEDBLAZE_BIND` | `127.0.0.1:8869` | the image sets `0.0.0.0:8869` |
| `EMBEDBLAZE_THREADS` | `1` | ONNX Runtime threads inside an operator, 1–64. Match `--cpus` (below) |
| `EMBEDBLAZE_MODEL_DIR` | `/opt/embedblaze/models` | body.onnx, embeddings.bin, tokenizer.json |
| `EMBEDBLAZE_MAX_CONNECTIONS` | `16` | open connections, 1–1024; more are answered 503 busy at once |
| `EMBEDBLAZE_MAX_PENDING` | `8` | requests being read or waiting for the engine, 1–256; more: 503 busy. Passage batches waiting for the engine may take at most half (rounded up); the rest stay free for queries |
| `EMBEDBLAZE_QUEUE_WAIT_S` | `30` | longest wait for the engine, per text, before 503 busy |
| `EMBEDBLAZE_HEADER_TIMEOUT_S` | `5` | total time for the request head; slower clients are dropped |
| `EMBEDBLAZE_BODY_TIMEOUT_S` | `10` | total time for the body |
| `EMBEDBLAZE_IO_TIMEOUT_S` | `10` | total time to write the answer |
| `EMBEDBLAZE_SHUTDOWN_S` | `20` | after SIGTERM, how long requests in flight get before the process exits |

Seconds must be from 0.001 to 86,400; counts whole numbers in range; a value that isn't UTF-8 is an error, not
"unset". Anything else: exit 1 with the variable's name.

Command line:

| | |
|---|---|
| `embedblaze` | serve until SIGTERM or SIGINT |
| `embedblaze --health` (or `--healthcheck`) | exit 0 if the server on `EMBEDBLAZE_BIND`'s port on this machine answers `GET /health` 200, else 1. The image's `HEALTHCHECK` (distroless: no shell, no curl) |
| `embedblaze --bench` | load the model and time it: one JSON line (latency percentiles, memory) |
| `embedblaze --memory-peak` | this container's cgroup memory peak, bytes |
| `embedblaze --version`, `--help` | |

Exit codes: **0** stopped by a signal, or a flag succeeded; **1** a setting, a model file, the port, or `--health`
failed; **2** an unknown argument.

## Operating it

**Readiness and liveness.** The server reads and checks the three model files (SHA-256) and loads the model before
it opens its port, so **any 200 from `/health` means ready**: there is no "up but loading" state. Liveness is the
same probe: `/health` is answered by the connection's own thread, never by the engine, so it stays quick while the
engine is busy. Two things make it fail on a live process, both by design: all `EMBEDBLAZE_MAX_CONNECTIONS` taken
(503 busy, the same overload a caller would see), and the seconds after SIGTERM (the port is closed). Docker never
restarts a container for being unhealthy, so the health status is for dashboards and orchestrators; a crash is
handled by `--restart`.

**Stopping.** On SIGTERM (`docker stop`) or SIGINT the server closes its port at once (new connections are refused,
so callers fall back immediately), answers the requests it already has, and exits 0 when they are done or after
`EMBEDBLAZE_SHUTDOWN_S` (20 s), whichever is first; requests still running then are closed unanswered. A second
signal exits at once. Give the container a stop timeout above `EMBEDBLAZE_SHUTDOWN_S` (`--stop-timeout 25`;
Docker's default is 10 s), or Docker kills it first. The largest request (64 texts of 512 tokens) takes ~22 s on 1
thread, so a backfill should send smaller batches (32 texts) if stops must never cut one.

**Overload.** Past the bounds the server answers 503 at once rather than queueing: past
`EMBEDBLAZE_MAX_CONNECTIONS` a helper thread answers busy (so a flood never slows the accept loop), past
`EMBEDBLAZE_MAX_PENDING` the request is answered before its body is read, and a passage batch past half of it is
answered as soon as it is parsed, so a backfill sending many batches at once can't leave queries without a place.
Slow clients are dropped at the head, body and write deadlines. Every bound is a memory bound: at most 8 bodies of
512 KB, `texts` read one string at a time and refused at the 65th (130,000 tiny strings in one body never become
130,000 strings), and one 512-token forward pass.

**Callers that give up.** Between two texts of a batch the server checks whether the client is still connected;
if it has closed its connection (a caller's timeout), the rest of the batch is dropped instead of running for
nobody. A client that half-closes its socket after sending the body is taken as gone too (HTTP clients don't).

**Known limit: connections before the token.** A connection takes one of the `EMBEDBLAZE_MAX_CONNECTIONS` slots
before its head (and so its token) is read, and keeps it up to `EMBEDBLAZE_HEADER_TIMEOUT_S` (5 s). Someone who can
reach the port without the token can therefore keep the slots full by trickling heads, and callers get 503 busy
(they fall back; nothing crashes or grows). This is inherent to authenticating in HTTP; the defence is the network:
publish the port on a private address only, to the callers.

**Queries first.** The engine runs one text at a time. Between two texts, a waiting query goes before the next
passage, so a query waits for at most the text in hand (~0.35 s for 512 tokens on one thread, usually far less)
plus the queries ahead of it. Passages are never starved unless queries fill the engine completely.

**Errors.** A panic while answering a request is caught: that request gets 500 `{"code":"internal"}`, every lock it
held is released, and the process serves on. The panic is logged by source line only (a message could quote text).

**Metrics.** `GET /metrics`, Prometheus text format: `embedblaze_requests_total{route,status}`,
`embedblaze_busy_total{limit="connections"|"pending"|"engine"}`, `embedblaze_embed_seconds` (histogram by `kind`,
queue included, 5 ms to 60 s), `embedblaze_texts_total{kind}`, `embedblaze_tokens_total{kind}`,
`embedblaze_connections_open`, `process_resident_memory_bytes` (Linux) and `embedblaze_build_info{version,model}`.
Counts only: never a text, a vector or the token. **It needs no token, like `/health`:** it reveals no more than
traffic volume, which the private network already bounds, and the token grants the right to spend CPU on
embeddings, so handing it to a metrics scraper would spread that capability for no gain. If your network can't be
trusted with request counts, don't publish the port beyond the callers.

**Logs.** One JSON line per request on stderr: route, kind, status, number of texts, total characters, tokens,
queue and inference ms. Never the texts, the vectors or the token. `/health` and `/metrics` are logged only when
they fail.

## Deploying beside an application

Recommended container options for a shared server (the numbers are under "Numbers"):

| Option | Value | Why |
|---|---|---|
| `--memory` / `--memory-swap` | `192m` / `192m` | peaks measured 111–122 MiB, 148 MiB under attack; equal values forbid swap, so it never adds to the host's swapping |
| `--cpus` | `1` (`EMBEDBLAZE_THREADS=1`) | a backfill can take one core, never more; queries still get their turn between texts |
| | `2` (`EMBEDBLAZE_THREADS=2`) | where two cores are spare: passages ~1.8× faster |
| `--stop-timeout` | `25` | above `EMBEDBLAZE_SHUTDOWN_S` (20) |
| `--read-only --cap-drop ALL --security-opt no-new-privileges` | | it writes nothing and needs no privilege |
| `--restart` | `unless-stopped` | |
| health | the image's `HEALTHCHECK` (`embedblaze --health`) | |

Keep `EMBEDBLAZE_THREADS` equal to `--cpus`: more threads than the CPU quota only adds throttling. Callers should
use a short read timeout for queries (2 s is plenty: a query takes 4–10 ms plus at most one text's wait), a long one
for passage batches (60 s), and treat any error or 503 as "fall back" (e.g. to keyword search).

With Kamal, as an accessory:

```yaml
accessories:
  embed:
    image: embedblaze:0.2.0
    host: 10.0.0.5
    port: "10.0.0.5:8869:8869"     # the private address only
    env:
      secret: [ EMBEDBLAZE_TOKEN ]
      clear:
        EMBEDBLAZE_THREADS: 1
    options:
      memory: 192m
      memory-swap: 192m
      cpus: 1
      stop-timeout: 25
      read-only: true
      cap-drop: ALL
      security-opt: no-new-privileges
```

## Numbers

Measured 2026-12-10 in a Linux container (Kiri on an Apple M2 Pro: a 2-vCPU linux/arm64 VM), this repository's
image, `--read-only --cap-drop ALL --memory 192m --memory-swap 192m`. "Peak" is the cgroup's `memory.peak` (resident
memory plus page cache and socket buffers charged to the container). Each scenario is `build/loadtest.py`, 120 s,
on a fresh container; 0.1.0 is the previous release under the same load. Never OOM-killed.

| Scenario | 0.1.0 | 0.2.0 |
|---|---|---|
| idle after start, peak | 88–121 MiB | 87–90 MiB |
| **max**: 4 clients at once, each sending 64 texts of 512+ tokens (the largest request), peak | 115 MiB | 117 MiB |
| **backfill**: one client, 32-passage batches of 10–400 words, peak / batch p50 | 116 MiB / 4.8 s | 116 MiB / 4.8 s |
| **during**: backfill + one query every 200 ms (2 s client timeout), query p50 / p95 / max | 622 / 1,742 / 1,926 ms; **43 of 64 queries timed out** | **85 / 250 / 295 ms**, 0 failed (`--cpus 1`: 95 / 255 / 311 ms) |
| during, peak | 157 MiB | 117–122 MiB |
| **storm**: backfill + 4 clients sending queries back to back, queries answered / 503 or timed out | 268 / 1,217 | **11,682 / 0** (`--cpus 1`), p95 174 ms |
| storm, backfill batches done in 120 s | 25 | 9 (queries take the engine; passages still get a turn every 250 ms) |
| the review's memory attack (8 clients each of 130,000-string bodies, 64 × 512-token batches, slow readers, half-sent 512 KB bodies; 45 s), peak / in use | 169 MiB / 156 MiB | **148 MiB / 125 MiB** |

With `--cpus 2 -e EMBEDBLAZE_THREADS=2`: backfill batches 3.0 s instead of 5.2 s (p50), queries during the backfill
57 / 160 / 213 ms (p50 / p95 / max), peak 122 MiB.

**linux/amd64** (the same image built for x86_64, run under emulation on the same machine): idle peak 99–104 MiB,
backfill peak 131 MiB, max scenario peak 142 MiB (its batches could not finish within the clients' 120 s under
emulation, so this is load without answers). x86_64 runs ~10–25 MiB above arm64; still within 192m. Speed under
emulation means nothing, so only memory is reported.

**Latency in the process** (`--bench`, macOS, release build): one query 4.2 ms p50 / 5.3 ms p95 on 1 thread
(3.6 / 4.2 on 2); 32 passages of ~300 tokens 4.3 s on 1 thread, 2.4 s on 2 (~135 ms and ~75 ms a passage). The
largest request (64 × 512 tokens) takes ~22 s on 1 thread. Tokenizing is not the cost (~60 ms for 64 × 8,000
characters). Start-up, SHA-256 checks included, under 1 s.

## Accuracy

**Vectors** vs the reference, sentence-transformers e5-small fp32, per text, on the 32 fixture texts (English,
Devanagari Nepali, Hindi, romanised Nepali, Spanish, French, German, Portuguese, Japanese, Chinese, Arabic, emoji,
empty and whitespace-only, control characters, full-width, two 512-token texts): cosine **min 0.9961, mean 0.9983**.

**Token ids**: 32 / 32 fixture texts identical to Hugging Face's fast tokenizer (transformers 5.27, tokenizers
0.23.3), and **102,666 / 102,666** in the differential test (`build/tokenizer_diff.py`: 100,000 generated texts of
mixed scripts, combining marks, zero-width and RTL characters, emoji sequences, odd whitespace, special tokens and
512-token runs, plus the fuzzers' corpus).

**Retrieval**, an 18-query multilingual check (10 passages; en, ne, romanised ne, hi, es, fr, de;
`build/eval_retrieval.py`): embedblaze 0.2.0 **top-1 14/18, MRR 0.823**, the same as 0.1.0; fp32 sentence-transformers
top-1 13/18, MRR 0.794 (int8 noise, not a real gain). Both miss the same Nepali and romanised-Nepali queries: that
is the model, not the quantization.

**Batching.** The model quantizes its activations per tensor at run time, so a text batched with others and their
padding gets a different vector (cosine 0.9964 to itself alone), and batching measured no faster on CPU (32 × 300
tokens: 3.66 s one by one vs 3.73 s batched, 1 thread). So texts run one at a time: the same text always gets the
same vector, whatever it is sent with.

## How the memory got from ~450 MB to ~100 MB

The straightforward design (e5-small int8 as published, Hugging Face tokenizers) measured 390–450 MB. What changed,
each measured:

| Step | Effect |
|---|---|
| Tokenizer: own Unigram implementation over one string + sorted offsets, vocabulary streamed from tokenizer.json | ~9 MB instead of ~400 MB (HF `tokenizers` builds a trie of hash maps) |
| Word-embedding table (250,037 × 384, 96 M of the 118 M parameters) cut out of the graph at build time and read row by row with `pread` | 0 MB resident instead of 96 MB int8 (or 384 MB when ONNX Runtime expands it to fp32); only rows a text uses are read, through the page cache |
| One text per forward pass | no padding; activations bounded by one 512-token text (attention 12 × 512 × 512 floats) |
| ONNX Runtime: CPU arena off, memory pattern off, Extended (not All) graph optimizations, intra-op spinning off | All vs Extended: peak 110 vs 103 MiB at the same speed |
| Loading in sequence, files streamed through SHA-256, `malloc_trim` after each request (glibc) | the loading peaks don't stack: 78 MiB after load instead of 144 |
| macOS: `MallocLargeCache=0` (the server re-executes itself with it); Linux: the model files' and table rows' pages dropped from the page cache | backfill peak 188 → 98 MiB (macOS), cgroup peak 191 → 115 MiB (Linux) |

The Linux page cache is charged to the container: reading all 136 MB of model files at start put the cgroup at
191 MiB before the first request. The kernel could reclaim it, so it was never an OOM risk, but it hid the real
headroom; pages are now dropped every 8 MiB while hashing, after ONNX Runtime has read body.onnx, and after each
text for the table (read without readahead).

**Quantization.** intfloat's own `model_qint8_avx512_vnni.onnx` (per-tensor weights) reached only cosine 0.987 on a
512-token English text. Built here instead from intfloat's fp32 export (`build/prepare_model.py`): dynamic int8,
weights per output channel, MatMuls only, with the feed-forward down-projections of layers 3–5 kept fp32 (+5 MB).

| Variant (min / mean cosine vs fp32 on the fixture) | min | mean |
|---|---|---|
| intfloat qint8 (per tensor) | 0.9872 | 0.9962 |
| own, per channel, all MatMuls int8 | 0.9895 | 0.9964 |
| own, per channel, FFN-down fp32 in all 12 layers (+21 MB) | 0.9967 | 0.9988 |
| **own, per channel, FFN-down fp32 in layers 3–5 (+5 MB): shipped** | **0.9961** | **0.9983** |

Vocabulary trimming was evaluated and not built: with the table on disk it saves no memory, and removing tokens
changes how text is split, so vectors would drift from the reference.

## Tokenizer parity

`src/tokenizer.rs` reproduces transformers 5's XLM-R fast tokenizer, which rebuilds the pipeline from
tokenizer.json: special tokens split first; sentencepiece's precompiled nmt_nfkc charsmap per grapheme; whitespace
split; Metaspace `▁`; Unigram Viterbi with tokenizers' tie-breaking; unknown runs fused; `<s> … </s>` cut at 512.
It is not tokenizer.json's own pipeline (which keeps a trailing `▁` and collapses spaces differently):
transformers 5 and sentence-transformers both use the rebuilt one, and so does this.

Graphemes must be split exactly as tokenizers splits them, so `unicode-segmentation` is pinned to the version
tokenizers 0.23 ships (1.13.3): 1.14's Unicode 18 conjunct rule groups "no-break space + virama + consonant"
differently, and the differential test caught it (8 of 20,000 texts).

## Building and testing

The three model files come from the Dockerfile's `models` stage (pinned downloads, outputs checked against the
SHA-256s that `src/lib.rs` also pins):

```sh
docker build --target models --output type=local,dest=../embedblaze-models .   # outside the repo
export EMBEDBLAZE_MODEL_DIR=$PWD/../embedblaze-models
cargo test --release
```

- unit tests: HTTP head and JSON parsing, malformed text, settings ranges, a panic answered 500, the query lane;
- `tests/parity.rs`: ids vs Hugging Face for every fixture text and every text the differential test once caught,
  vectors vs fp32 (cosine ≥ 0.99), the same vector alone or in a batch;
- `tests/server.rs`: the contract and every error code, hostile text, the 512-token cut, metrics, connection and
  queue limits, a connection flood, slowloris (head and body), huge headers, chunked bodies, pipelined keep-alive,
  queries overtaking a passage batch, SIGTERM (finish, and the deadline), flags and exit codes, bad settings, no
  text in logs, a changed model file refused.

**Fuzzing** (cargo-fuzz, nightly): `fuzz/fuzz_targets/tokenizer.rs` (any text: no panic, `<s> … </s>`, 2–512 ids in
the vocabulary) and `fuzz/fuzz_targets/http.rs` (any bytes through the head parser, the POST checks and the JSON
body). `EMBEDBLAZE_MODEL_DIR=... cargo +nightly fuzz run tokenizer`. Run for 15 minutes each (253,458 tokenizer
inputs, 21.5 million HTTP inputs, AddressSanitizer on): no crash, no leak, no timeout. **Differential tokenizer test** against Hugging
Face, on generated texts and the fuzz corpus (see the script's header for the command):
`build/tokenizer_diff.py`. Load scenarios: `build/loadtest.py`.

**CI** (`.github/workflows/ci.yml`, GitHub-hosted runners): rustfmt, clippy `-D warnings` on both feature sets,
unit tests, `cargo deny` (licences, advisories, sources; `deny.toml`) and `cargo audit`; the full suite against the
model files and the ONNX Runtime the image ships; a minute of each fuzz target; the image built and run read-only,
without capabilities, in 192 MB, checked to refuse a start without a token, turn healthy, answer a 64-text batch
under 160 MiB peak and stop cleanly on `docker stop`; an SBOM (CycloneDX, syft) as an artifact.

**Supply chain.** Base images pinned by version and multi-arch digest; the model, tokenizer and ONNX Runtime
downloads pinned by SHA-256 (`ADD --checksum`), the Python build tools by hash (`--require-hashes`), every model
file checked again by the server at each start; crates pinned by Cargo.lock (`--locked`).

Features: `download-binaries` (default: ONNX Runtime linked in, nothing to install, for local builds) and
`load-dynamic` (ONNX Runtime loaded from `ORT_DYLIB_PATH` at run time, as in the image). macOS builds link clang's
compiler-rt (build.rs) for ONNX Runtime's CoreML availability checks.
