# HTTP API

The machine-readable version is [openapi.yaml](openapi.yaml) (OpenAPI 3.1). Client examples:
[examples/](../examples/).

## `POST /v1/embed`

```sh
curl -s -H "Authorization: Bearer $TOKEN" -H 'Content-Type: application/json' \
  -d '{"kind":"query","texts":["how do I reset my password?"]}' localhost:8869/v1/embed
```

```json
{"model":"multilingual-e5-small-int8@03e0c802214a","dims":384,"vectors":[[0.06014249,-0.004866666,0.013680856, ...]]}
```

| Field | |
|---|---|
| `kind` | `query` for what a user searches with, `passage` for the documents searched. The server adds e5's prefix (`query: ` or `passage: `); send the raw text. |
| `texts` | 1 to 64 strings, each at most 8,000 characters (Unicode code points). |

Other fields are ignored. The body is at most 524,288 bytes and needs `Content-Length` (chunked bodies get 411).

The answer has one vector per text, in input order, each 384 numbers, L2-normalized: the dot product of two
vectors is their cosine similarity.

**`model`** is `multilingual-e5-small-int8@` plus the first 12 hex digits of the SHA-256 of the model file. Store it
beside every vector. Vectors with different keys are not comparable: when the key changes, re-embed.

**Long texts are cut at 512 tokens** (the model's limit, counting `<s>`, the prefix and `</s>`). Nothing after the
cut changes the vector, so split documents into chunks. How many tokens 800 characters make, with this tokenizer
and the `passage: ` prefix:

| 800 characters of | tokens |
|---|---|
| English prose | 197 |
| Nepali (Devanagari) prose | 201 |
| Hindi (Devanagari) prose | 216 |
| romanised Nepali | 219 |
| invoice-style codes (`INV-2024-00123 ...`) | 344 |
| emoji | 512 (cut) |

**The same text always gets the same vector**, whatever it is sent with: texts run one at a time (see
[design.md](design.md#one-text-at-a-time)).

## `GET /health`

No token. `200 {"status":"ready","model":"multilingual-e5-small-int8@03e0c802214a","dims":384}`. The port opens only
after the model is loaded and checked, so any 200 means ready.

## `GET /metrics`

No token, unless `EMBEDBLAZE_METRICS_TOKEN` is set: then `Authorization: Bearer <it>`, or 401 `unauthorized`. Prometheus text format; the list is in [operations.md](operations.md#metrics).

## Errors

Every error is JSON, `{"code":"..."}`:

| Status | `code` | When |
|---|---|---|
| 400 | `bad_json` | not JSON, not UTF-8, a lone surrogate, wrong types, a repeated key |
| 400 | `bad_kind`, `no_texts`, `too_many_texts`, `text_too_long` | the body breaks the rules above |
| 400 | `bad_request` | malformed HTTP, a bad `Content-Length`, more body than declared |
| 401 | `unauthorized` | missing or wrong token (checked before the body is read) |
| 404 | `not_found` | another path |
| 405 | `method_not_allowed` | wrong method on a known path; `Allow` names the right one |
| 411 | `length_required` | no `Content-Length`, or `Transfer-Encoding` present |
| 413 | `body_too_large` | `Content-Length` above 524,288 (checked before the body is read) |
| 431 | `headers_too_large` | request head over 8,192 bytes |
| 500 | `internal` | an engine error or a bug; the server carries on |
| 503 | `busy` | too many connections, too many requests waiting, or no turn on the engine within `EMBEDBLAZE_QUEUE_WAIT_S` |

For `/v1/embed` the checks run in this order: token, declared length, a place in the queue, then the body.

## Calling it well

- **One request per connection.** Every answer is `Connection: close`; there is no keep-alive.
- **Timeouts.** A query takes a few milliseconds plus at most one passage text's wait (see
  [benchmarks.md](benchmarks.md)), so 2 s is plenty. Give passage batches 60 s.
- **Treat any error or 503 as "fall back"**, e.g. to keyword search, and retry later. 503 means a bound was full; it
  never queues past it.
- **Backfills**: batches of 32 passages, one or two at a time. More at once only wait longer; passage batches can
  take at most half the queue, so queries keep a place.
