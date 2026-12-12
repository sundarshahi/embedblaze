# embedblaze

A small, self-hosted text-embedding server. Text in, 384-number vectors out, for meaning-based search in 100
languages. **multilingual-e5-small** (int8) on ONNX Runtime, CPU only, in **about 100 MB of memory**.

[![CI](https://github.com/sundarshahi/embedblaze/actions/workflows/ci.yml/badge.svg)](https://github.com/sundarshahi/embedblaze/actions/workflows/ci.yml)
[![OpenSSF Scorecard](https://api.scorecard.dev/projects/github.com/sundarshahi/embedblaze/badge)](https://scorecard.dev/viewer/?uri=github.com/sundarshahi/embedblaze)

- **Small and bounded**: ~90 MiB after start, under 125 MiB peak under load, in a 192 MiB container. Every queue
  and connection is bounded, so memory stays flat under overload.
- **Fair**: a search query goes before the next backfill text, so search stays fast while documents are embedded.
- **Exact**: the same token ids as Hugging Face's tokenizer on 102,666 / 102,666 test texts; vectors within cosine
  0.996 of the fp32 model.
  The reference is `transformers` 5. Raw `tokenizers` (`Tokenizer.from_file`) and TEI-style servers add a trailing
  `▁` to texts that end in whitespace or contain U+0085, so don't mix their vectors with embedblaze's.
- **Private**: bearer token, the model pinned by SHA-256, no text, vector or token ever logged. Distroless,
  non-root, read-only, no network needed. Signed images with build provenance.

## Quick start

```sh
TOKEN=$(openssl rand -hex 32)       # the callers need the same value
docker run -d --name embedblaze --read-only --cap-drop ALL --security-opt no-new-privileges \
  --memory 192m --memory-swap 192m --stop-timeout 25 \
  -p 127.0.0.1:8869:8869 -e EMBEDBLAZE_TOKEN="$TOKEN" ghcr.io/sundarshahi/embedblaze:0.4.0

curl -s localhost:8869/health
# {"status":"ready","model":"multilingual-e5-small-int8@03e0c802214a","dims":384}

curl -s -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"kind":"query","texts":["how do I reset my password?"]}' localhost:8869/v1/embed
# {"model":"multilingual-e5-small-int8@03e0c802214a","dims":384,"vectors":[[...384 numbers...]]}
```

Keep the port on a private network ([why](docs/security.md#what-it-does-not-defend)). To build the image yourself:
`docker build -t embedblaze .` (downloads the pinned model and checks every file's SHA-256).

Client examples: [curl](examples/curl.sh), [Python](examples/client.py), [Ruby](examples/client.rb).

## The API at a glance

| | |
|---|---|
| `POST /v1/embed` | `Authorization: Bearer <token>`, body `{"kind":"query"\|"passage","texts":["..."]}`: 1–64 texts, ≤ 8,000 characters each, ≤ 512 KB |
| 200 | `{"model":"<model key>","dims":384,"vectors":[[...], ...]}`, in input order, L2-normalized |
| errors | `{"code":"..."}`: 400, 401, 404, 405, 411, 413, 431, 500, 503 `busy` (fall back and retry later) |
| `GET /health` | 200 when ready, no token |
| `GET /metrics` | Prometheus text, counts only; no token unless `EMBEDBLAZE_METRICS_TOKEN` is set |

Store the model key beside each vector: a new key means re-embed. Texts over 512 tokens are cut. Details:
[docs/api.md](docs/api.md) and [docs/openapi.yaml](docs/openapi.yaml).

## Numbers

In a Linux container with 2 vCPUs (arm64), `--memory 192m`, read-only, one engine thread
([how measured](docs/benchmarks.md)):

| | |
|---|---|
| start to ready | ~0.4 s |
| memory after start / peak under load | ~90 MiB / 113–123 MiB |
| one query, model time | ~6 ms |
| query p50 / p95 while a backfill runs | 93 / 250 ms |
| backfill, 32 passages of 10–400 words | ~5 s a batch |
| image | 179 MB (model files 141 MB of it) |
| retrieval check (18 queries, 7 languages) | top-1 14/18, MRR 0.823 |

## Documentation

- [docs/api.md](docs/api.md): the HTTP API, errors, how to call it well; [openapi.yaml](docs/openapi.yaml)
- [docs/operations.md](docs/operations.md): settings, health, stopping, limits, metrics, logs, sizing, Docker
  Compose, Kamal and Kubernetes
- [docs/design.md](docs/design.md): architecture, the query lane, the memory story, quantization, the tokenizer
- [docs/benchmarks.md](docs/benchmarks.md): how every number was measured, and how to measure again
- [docs/security.md](docs/security.md): threat model, known limits, verifying a release image
- [CONTRIBUTING.md](CONTRIBUTING.md), [SECURITY.md](SECURITY.md), [CHANGELOG.md](CHANGELOG.md)

## Licence

Apache-2.0 ([LICENSE](LICENSE), [NOTICE](NOTICE)). The model, intfloat/multilingual-e5-small, is MIT. An
independent project, not affiliated with the model's authors.
