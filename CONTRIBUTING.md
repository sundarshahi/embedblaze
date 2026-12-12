# Contributing to embedblaze

Thanks for helping. The most useful contributions, in order:

1. **A text that gets different token ids than Hugging Face's tokenizer**, or a vector far from the fp32 model's.
   Include the text (made up) and both outputs.
2. **A request that crashes the server, hangs it, or grows its memory** past what [docs/](docs/) says.
3. **Measurements on other machines** (x86-64 servers especially), with the command you ran.
4. **Fixes to the docs** where they are wrong or unclear.

embedblaze stays small on purpose: one model, CPU only, ~100 MB of memory. A change that adds memory, latency or
API surface needs a measurement that shows why it's worth it. [docs/design.md](docs/design.md) says why each
default is what it is; please read it before changing behaviour.

> **Never paste real documents, real tokens or real addresses** in an issue, a test or a commit. Use made-up text.

## Set up

Rust 1.92 or newer, on macOS or Linux, and Docker (or a Docker-compatible engine) to build the model files.

```sh
git clone https://github.com/sundarshahi/embedblaze
cd embedblaze
docker build --target models --output type=local,dest=../embedblaze-models .   # outside the repo, ~470 MB download
export EMBEDBLAZE_MODEL_DIR=$PWD/../embedblaze-models
cargo test --release
```

The `models` stage downloads intfloat's fp32 model at a pinned revision, checks its SHA-256, builds the int8 files
and checks them against the SHA-256s `src/lib.rs` pins. `cargo test --lib` needs no model files.

To run it:

```sh
export EMBEDBLAZE_TOKEN=$(openssl rand -hex 32)   # callers need the same value
cargo run --release
```

## Where things are

| Path | What it does |
|---|---|
| `src/main.rs` | the command line, settings, signals, `--bench` |
| `src/server.rs` | HTTP, the queue and the query lane, limits, metrics, logs |
| `src/lib.rs` | the engine: model files, SHA-256 pins, ONNX Runtime, the embedding table |
| `src/tokenizer.rs` | the XLM-R Unigram tokenizer |
| `tests/parity.rs` | token ids vs Hugging Face, vectors vs fp32 |
| `tests/server.rs` | the HTTP contract, hostile input, limits, SIGTERM, logs |
| `fuzz/` | cargo-fuzz targets: the tokenizer and the HTTP/JSON parsers |
| `build/` | model preparation, fixtures, the differential tokenizer test, load scenarios, the retrieval check |
| `docs/` | API (with `openapi.yaml`), operations, design, benchmarks, security |
| `examples/` | clients (curl, Python, Ruby) and deployment files (Compose, Kubernetes) |

## Before you open a pull request

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --release            # with EMBEDBLAZE_MODEL_DIR set
```

- Keep changes small and focused; one pull request per change.
- A bug fix comes with a test that fails without the fix.
- **Vectors must not change** unless that is the point. The parity tests and `build/eval_retrieval.py`
  (top-1 14/18, MRR 0.823) must give the same results. The model key is derived from body.onnx only, so if
  embeddings.bin, tokenizer.json or the tokenizer's output change, change the key's prefix in `src/lib.rs` too, and
  say so in `CHANGELOG.md`: users must re-embed.
- A change to the tokenizer runs `build/tokenizer_diff.py` (see its header) with 100,000 texts: zero differences.
- An API change updates `docs/api.md` and `docs/openapi.yaml` (a unit test checks every error code is in it).
- A claim about memory or speed comes with the command that measured it, ideally `build/loadtest.py` in a
  container with `--memory 192m` ([docs/benchmarks.md](docs/benchmarks.md)).
- Comments explain *why* in a line or two; longer explanations belong in the pull request.

## Fuzzing

```sh
cargo +nightly fuzz run tokenizer -- -max_total_time=300     # needs EMBEDBLAZE_MODEL_DIR
cargo +nightly fuzz run http -- -max_total_time=300
```

When a target fails, fix the cause and add the input as a unit test.

## Releasing (maintainers)

1. Update the version in `Cargo.toml` (then `cargo check` and `cd fuzz && cargo check` to update both
   `Cargo.lock`s), `docs/openapi.yaml` and the image tags in `docs/` and `examples/`; move the `CHANGELOG.md`
   entries under it.
2. Push the commit to `main` and wait for CI: the release workflow refuses a commit without a green CI run.
   Then tag: `git tag -a v0.3.1 -m v0.3.1 && git push origin v0.3.1`.
3. Approve the `release` environment if it asks. The [release workflow](.github/workflows/release.yml) checks the tag against `Cargo.toml`, builds and pushes
   the image for linux/amd64 and linux/arm64, signs it, attests provenance and SBOMs, and publishes the GitHub
   release with the CHANGELOG section as notes.

## Security issues

Please don't open a public issue. See [SECURITY.md](SECURITY.md).

## Licence

By contributing you agree that your work is licensed under Apache-2.0, like the rest of embedblaze.
