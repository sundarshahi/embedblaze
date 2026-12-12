# Changelog

## 0.4.0 (2026-12-12)

- **`EMBEDBLAZE_METRICS_TOKEN`.** Set, `/metrics` answers only `Authorization: Bearer <it>` (401 otherwise); unset,
  it stays open as before. A token of its own, so the scraper never holds the one that embeds. `Settings` gains
  `metrics_token`. Test: `metrics_ask_for_their_token_when_one_is_set`.
- **The model key follows all three pinned files.** A new tokenizer.json or embeddings.bin changes the vectors as
  much as a new body.onnx, but the key came from body.onnx alone, so vectors stored before would have looked
  current. Any other set of files now gets a key from all three pins. The files served today keep their key
  (`@03e0c802214a`): stored vectors stay valid. Test: `model_key_follows_every_pinned_file`.

## 0.3.1 (2026-12-12)

- **Queries no longer wait behind concurrent passage batches.** With two or more batches taking turns, the waiting
  passage counted the other batch's text as starving time and went before waiting queries, again and again: a
  query waited 16 s behind two 64 x 512-token batches. Waiting while another passage holds the engine no longer
  counts toward STARVED. Test: `a_query_goes_next_while_passages_take_turns`.
- **Header values with control bytes are refused.** A NUL, a bare CR or another control byte (tab aside) in a
  header value now answers 400 `bad_request`, as RFC 9110 asks; before, `X: a\0b` was accepted. Nothing reflected
  or forwarded headers, so this closes no hole today. Test: `heads`.
- README: the token ids match `transformers` 5, not raw `tokenizers` or TEI, for texts ending in whitespace or
  containing U+0085.

## 0.3.0 (2026-12-10)

Documentation, open-source project files, release signing and a faster start. The model files and the model key
(`multilingual-e5-small-int8@03e0c802214a`) are unchanged, so stored vectors stay valid; the API is unchanged.

- **Starts in half the time.** sha2 0.11 uses the CPU's SHA-256 instructions on arm64 too (0.10 needed a feature
  for that), and every start checks the model files' SHA-256. In the container, start to ready went from 0.89 s
  to 0.42 s (median of 7 starts; loading 0.80 s to 0.34 s). x86-64 used SHA-NI already. Vectors are byte-for-byte
  the same.
- **Smaller binary.** `strip = true` in the release profile: 1.12 MB to 0.86 MB. `panic = "abort"` was measured
  (65 KB less) and rejected: a panic while answering must stay a 500, not end the process.
- **Docs.** A short README; `docs/` for the API (with an OpenAPI 3.1 description, validated in CI, and a unit test
  that every error code the server sends is in it), operations, design, benchmarks and security (threat model,
  known limits, how to verify a release image). Client examples for curl, Python and Ruby, run in CI against the
  image; Docker Compose and Kubernetes examples.
- **Releases.** A tag `v*` builds the image for linux/amd64 and linux/arm64, pushes it to
  `ghcr.io/sundarshahi/embedblaze`, signs it with cosign (Sigstore keyless), attests SLSA build provenance and a
  CycloneDX SBOM per platform, and publishes the GitHub release with this file's section as notes.
- **Supply chain.** Every GitHub Action pinned by commit; read-only workflow permissions by default, write only
  where a job needs it; OpenSSF Scorecard and CodeQL (Rust and the workflows); actionlint in CI; Dependabot for
  crates, actions and base images, weekly and grouped. Base images moved into the `FROM` lines so Dependabot can
  update them.
- **Licences in the image**, in `/opt/embedblaze/licenses`: this project's LICENSE and NOTICE, ONNX Runtime's
  licence and third-party notices, and the licence texts of every crate compiled into the binary.
- **Fixed:** a 405 answer's `Allow` header said `GET, POST` on every path; it now names the path's own method
  (`POST` for `/v1/embed`, `GET` for the others). Found by Schemathesis against the new OpenAPI description, which
  now runs in CI against the image.
- **Model files are checked before they are parsed.** body.onnx was hashed after ONNX Runtime had loaded it (a
  mismatch never ran, but a hostile file reached ONNX Runtime's parser); it is now hashed first and, on Linux,
  loaded from the same open file. Errors for a missing file name the full path.
- **`--health`** connects to the address in `EMBEDBLAZE_BIND` (its loopback when that is `0.0.0.0` or `::`), so it
  works for IPv6 and non-loopback binds; a bind that doesn't parse now fails instead of trying port 8869.
- The 503 `busy` answer carries `X-Content-Type-Options: nosniff` like every other; `--memory-peak` ends its line.
- **MSRV corrected to 1.92**: ort 2.0.0-rc.15 needs it (the 1.85 in 0.2.0 was wrong). CI now builds with it.
- SECURITY.md (private reporting through GitHub), CONTRIBUTING.md, CODE_OF_CONDUCT.md (Contributor Covenant 2.1),
  issue and pull request templates; Cargo.toml metadata.

## 0.2.0 (2026-12-10)

Hardening for production. The model files and the model key (`multilingual-e5-small-int8@03e0c802214a`) are
unchanged, so stored vectors stay valid.

- **Queries go first.** The engine runs one text at a time and a waiting `kind=query` goes before the next passage
  text, so a query waits for at most the text in hand instead of a whole passage batch. Query p95 while a backfill
  runs: see README, "Numbers".
- **Graceful stop.** SIGTERM or SIGINT: stop accepting, answer the requests in flight within `EMBEDBLAZE_SHUTDOWN_S`
  (20 s), exit 0. A second signal exits at once.
- **Never down on bad input.** A panic while answering is a 500 `{"code":"internal"}` and the process serves on;
  hostile text (NUL, lone surrogates, 8,000-character runs of one character, combining marks, zero-width and RTL
  characters, emoji sequences, the 512-token edge) is tested; a client that reads slowly can't hold a connection
  past `EMBEDBLAZE_IO_TIMEOUT_S`; a connection flood is turned away by a helper thread so the accept loop never
  stalls; bytes a refused request left unread are drained so the answer isn't reset away.
- **Tokenizer fix, found by the differential test.** unicode-segmentation 1.14 groups "NBSP + virama + consonant"
  differently from the 1.13.3 that Hugging Face tokenizers 0.23 ships, which changed ids for such text. Pinned to
  1.13.3; 102,666 generated and fuzzed texts now give the same ids as Hugging Face.
- **Found by the independent break-it review, fixed, each with a test that fails without its fix:** a backfill
  sending 8+ batches at once took every queue place and turned queries into 503 (passage batches now wait in their
  own queue, at most half the places); batches whose callers had timed out kept the engine busy for minutes (a
  closed connection now stops its batch at the next text); a 512 KB body of 130,000 tiny strings grew to ~7 MB of
  heap before the 64-text check, a 169 MiB container peak with 8 at once (`texts` is now read one string at a time
  and refused at the 65th, and freed heap goes back after errors too); tiny timeouts (rounded to 0 s) and settings
  that aren't UTF-8 were accepted; `Content-Length` with leading zeros was 413; a head with bare LF line ends
  waited for the deadline instead of 400; a SIGTERM in the first milliseconds was not a clean stop.
- **`/metrics`** (Prometheus text): requests by route and status, 503s by the limit that was full, latency
  histograms by kind, texts and tokens, open connections, resident memory. No token, like `/health`: counts only.
- `/health` answers `{"status":"ready",...}`; `--healthcheck` is an alias of `--health`.
- Settings are checked at start: counts must be whole numbers in range, seconds above 0 and at most a day (a huge
  value used to panic). Exit codes documented (0, 1, 2).
- Fuzzing (cargo-fuzz: the tokenizer, the HTTP and JSON parsers), a differential tokenizer test against Hugging
  Face (`build/tokenizer_diff.py`), `cargo deny` and `cargo audit` in CI, an SBOM, LICENSE and NOTICE.
- CI on GitHub-hosted runners; tests run against the same ONNX Runtime the image ships.

## 0.1.0 (2026-12-10)

First version: multilingual-e5-small int8 on ONNX Runtime, own Unigram tokenizer, word-embedding table read from
disk, bearer token, bounded queue, ~100 MB resident.
