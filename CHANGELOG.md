# Changelog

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
