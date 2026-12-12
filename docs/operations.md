# Operations

## Settings

Environment variables. Anything out of range stops the start with exit 1 and the variable's name.

| Variable | Default | |
|---|---|---|
| `EMBEDBLAZE_TOKEN` | none | **required**, 32+ characters, no spaces (`openssl rand -hex 32`) |
| `EMBEDBLAZE_METRICS_TOKEN` | none | optional, the same rules: set, `/metrics` asks for it (`Authorization: Bearer`); give the scraper this one, not `EMBEDBLAZE_TOKEN` |
| `EMBEDBLAZE_BIND` | `127.0.0.1:8869` | the image sets `0.0.0.0:8869` |
| `EMBEDBLAZE_THREADS` | `1` | ONNX Runtime threads, 1–64. Keep it equal to the CPUs the container gets |
| `EMBEDBLAZE_MODEL_DIR` | `/opt/embedblaze/models` | body.onnx, embeddings.bin, tokenizer.json |
| `EMBEDBLAZE_MAX_CONNECTIONS` | `16` | open connections, 1–1024; more are answered 503 at once |
| `EMBEDBLAZE_MAX_PENDING` | `8` | requests being read or waiting for the engine, 1–256; more: 503. Passage batches may take at most half (rounded up) |
| `EMBEDBLAZE_QUEUE_WAIT_S` | `30` | longest wait for the engine, per text, before 503 |
| `EMBEDBLAZE_HEADER_TIMEOUT_S` | `5` | total time to send the request head |
| `EMBEDBLAZE_BODY_TIMEOUT_S` | `10` | total time to send the body |
| `EMBEDBLAZE_IO_TIMEOUT_S` | `10` | total time to read the answer |
| `EMBEDBLAZE_SHUTDOWN_S` | `20` | after SIGTERM, how long requests in flight get |

Seconds are 0.001 to 86,400; counts are whole numbers. A value that isn't UTF-8 is an error, not "unset".

## Command line

| | |
|---|---|
| `embedblaze` | serve until SIGTERM or SIGINT |
| `embedblaze --health` (or `--healthcheck`) | exit 0 if `GET /health` on `EMBEDBLAZE_BIND` (its loopback when that is `0.0.0.0` or `::`) answers 200; else 1. The image's `HEALTHCHECK` (distroless has no shell or curl) |
| `embedblaze --bench` | load the model and time it; prints one JSON line |
| `embedblaze --memory-peak` | this container's cgroup v2 memory peak, in bytes |
| `embedblaze --version`, `--help` | |

Exit codes: **0** stopped by a signal, or a flag succeeded; **1** a setting, a model file, the port, or `--health`
failed, or a second stop signal; **2** an unknown argument.

## Health and readiness

The server checks the three model files (SHA-256) and loads the model **before** it opens its port, so there is no
"up but loading" state: **any 200 from `/health` means ready**. Use the same probe for liveness: `/health` is
answered by the connection's own thread, never by the engine, so it stays fast while the engine is busy.

It fails on a live process in two cases, both on purpose: every connection slot is taken (503, the same overload a
caller sees), and after SIGTERM (the port is closed). Start-up takes about a second
([benchmarks.md](benchmarks.md)); a start period of 30 s is generous.

## Stopping

On SIGTERM (`docker stop`, Kubernetes) or SIGINT the server closes its port at once, so new connections are refused
and callers fall back, answers the requests it already has, and exits 0 when they are done or after
`EMBEDBLAZE_SHUTDOWN_S` (20 s). Requests still running then are closed unanswered. A second signal exits at once,
with status 1.

Give the container a stop timeout above `EMBEDBLAZE_SHUTDOWN_S` (Docker: `--stop-timeout 25`, default 10;
Kubernetes: `terminationGracePeriodSeconds: 25`, default 30). The largest request (64 texts of 512 tokens) takes
~22 s on 1 thread, so a backfill that must never be cut should send batches of 32.

## Limits and overload

Past a bound the server answers 503 `busy` at once instead of queueing:

- past `EMBEDBLAZE_MAX_CONNECTIONS`, a helper thread answers, so a flood never slows the accept loop;
- past `EMBEDBLAZE_MAX_PENDING`, before the body is read;
- a passage batch past half of `EMBEDBLAZE_MAX_PENDING`, as soon as it is parsed, so a backfill sending many
  batches at once can't leave queries without a place;
- a text that waits longer than `EMBEDBLAZE_QUEUE_WAIT_S` for the engine.

`/metrics` counts each case in `embedblaze_busy_total{limit=...}`.

**Queries go first.** The engine runs one text at a time. Between two texts, a waiting query goes before the next
passage, so a query waits for at most the text in hand (~0.35 s for 512 tokens on one thread, usually far less)
plus the queries ahead of it. A passage that has waited 250 ms goes next, so a query storm slows a backfill but
never stops it.

**Callers that give up.** Between two texts of a batch the server checks whether the client is still there. If
it closed its connection (its timeout), the rest of the batch is dropped instead of running for nobody.

## Metrics

`GET /metrics`, Prometheus text format. No token, unless `EMBEDBLAZE_METRICS_TOKEN` is set. Counts only: never a text, a vector or the token.

| Metric | |
|---|---|
| `embedblaze_requests_total{route,status}` | answers by route and status (499: the client went away) |
| `embedblaze_busy_total{limit}` | 503s by the bound that was full: `connections`, `pending`, `engine` |
| `embedblaze_embed_seconds{kind}` | histogram, time to a 200, queue included, 5 ms to 60 s |
| `embedblaze_texts_total{kind}`, `embedblaze_tokens_total{kind}` | work done |
| `embedblaze_connections_open` | connections being served |
| `process_resident_memory_bytes` | resident memory (Linux) |
| `embedblaze_build_info{version,model}` | always 1 |

Useful alerts: `rate(embedblaze_busy_total[5m]) > 0` (callers are falling back), and the p95 of
`embedblaze_embed_seconds{kind="query"}` above your callers' timeout.

## Logs

One JSON line per request on stderr: route, kind, status, number of texts, characters, tokens, queue and inference
milliseconds. Never the texts, the vectors or the token. `/health` and `/metrics` are logged only when they fail.
Start and stop are logged too (`ready` with `load_ms`, `stopping`, `stopped`).

```json
{"event":"request","route":"/v1/embed","kind":"query","status":200,"texts":1,"chars":20,"tokens":10,"queue_ms":0,"infer_ms":7,"total_ms":8}
```

## Sizing

Measured in a 2-vCPU Linux VM ([benchmarks.md](benchmarks.md)):

| | |
|---|---|
| memory | ~90 MiB after start; peaks of 113–123 MiB under load, 148 MiB under a memory attack. A limit of **192 MiB** leaves room |
| CPU | one core per `EMBEDBLAZE_THREADS`. A backfill uses it fully; queries get their turn between texts |
| a query | ~6 ms of model time; p50 / p95 93 / 250 ms while a backfill runs on 1 thread |
| a backfill | ~135 ms a passage of ~300 tokens on 1 thread, ~75 ms on 2 |
| disk | the image is 179 MB (the model files are 141 MB of it) |

`--cpus 2` with `EMBEDBLAZE_THREADS=2` makes passages ~1.8× faster where two cores are spare. More threads than the
CPU quota only add throttling.

## Deploying beside an application

The rules for every platform: **publish the port on a private address only**, give the same token to the callers,
limit memory to 192 MiB with no swap, run read-only without capabilities, and stop with a grace period above 20 s.
Pin the image by digest after [verifying it](security.md#verifying-a-release-image).

### docker run

```sh
TOKEN=$(openssl rand -hex 32)
docker run -d --name embedblaze --restart unless-stopped --read-only --cap-drop ALL \
  --security-opt no-new-privileges --memory 192m --memory-swap 192m --cpus 1 --stop-timeout 25 \
  -p 127.0.0.1:8869:8869 -e EMBEDBLAZE_TOKEN="$TOKEN" ghcr.io/sundarshahi/embedblaze:0.3.1
```

Docker never restarts a container for being unhealthy; the `HEALTHCHECK` status is for dashboards and
orchestrators, and a crash is handled by `--restart`.

### Docker Compose

[examples/compose.yaml](../examples/compose.yaml): no port is published; only containers on the `embedblaze`
network reach it, at `http://embedblaze:8869`.

```sh
export EMBEDBLAZE_TOKEN=$(openssl rand -hex 32)   # give the application the same value
docker compose -f examples/compose.yaml up -d
```

The application, in its own Compose file, joins that network:

```yaml
services:
  app:
    networks: [embedblaze]
networks:
  embedblaze:
    external: true
```

### Kamal

As an accessory, published on the server's private address:

```yaml
accessories:
  embed:
    image: ghcr.io/sundarshahi/embedblaze:0.3.1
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

### Kubernetes

[examples/kubernetes.yaml](../examples/kubernetes.yaml): a Deployment, a ClusterIP Service and a NetworkPolicy
that lets only pods labelled `embedblaze-client: "true"` in. Create the token first:

```sh
kubectl create secret generic embedblaze --from-literal=token="$(openssl rand -hex 32)"
kubectl apply -f examples/kubernetes.yaml
```

Readiness uses `/health` (any 200 means ready). Liveness only checks that the port accepts connections: `/health`
answers 503 while every connection slot is taken, and an overload should take the pod out of the Service, not
restart it. Requests and limits are equal (192Mi, 1 CPU), so it is never the first pod evicted and can't swap.
