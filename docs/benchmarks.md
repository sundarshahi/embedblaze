# Benchmarks

Every number in these docs comes from one of two runs, both on the same machine and setup:

- **0.3.0 run** (2026-12-10): 0.2.0 and 0.3.0 images side by side, the tables marked "0.2.0 → 0.3.0" below;
- **0.2.0 run** (2026-12-10): 0.1.0 against 0.2.0, the tables marked "from the 0.2.0 run".

## Setup

- A Linux VM with 2 vCPUs (linux/arm64) on an Apple M2 Pro, running containers with Kiri (a Docker-compatible
  engine). Each scenario starts a fresh container of this repository's image:

  ```sh
  docker run -d --name eb --read-only --cap-drop ALL --security-opt no-new-privileges \
    --memory 192m --memory-swap 192m -p 127.0.0.1:18869:8869 -e EMBEDBLAZE_TOKEN="$TOKEN" embedblaze
  ```

  No `--cpus`: the VM's 2 vCPUs, `EMBEDBLAZE_THREADS=1` (the default).
- **Peak** is the cgroup's `memory.peak`, read with `docker exec eb /opt/embedblaze/embedblaze --memory-peak`: resident
  memory plus page cache and socket buffers charged to the container.
- **Load**: [build/loadtest.py](../build/loadtest.py), stdlib Python, 120 s per scenario:

  ```sh
  URL=http://127.0.0.1:18869 TOKEN=$TOKEN python3 -I build/loadtest.py backfill 120
  ```

  | Scenario | |
  |---|---|
  | `backfill` | one client sending 32-passage batches of 10–400 mixed English/Devanagari words |
  | `during` | the backfill, plus a query every 200 ms with a 2 s client timeout (a busy search box) |
  | `storm` | the backfill, plus 4 clients sending queries back to back |
  | `max` | 4 clients at once, each sending 64 texts of 512+ tokens (the largest request) |

- **Start to ready**: from `docker run` to the first 200 from `/health`, polled every 20 ms; `load_ms` is from the
  server's `ready` log line (checking and loading the model files).
- **Retrieval**: [build/eval_retrieval.py](../build/eval_retrieval.py) against the running container
  (`uv run --with numpy python build/eval_retrieval.py`, `URL` and `TOKEN` set).

## 0.2.0 → 0.3.0

| | 0.2.0 | 0.3.0 |
|---|---|---|
| start to ready (7 starts each) | 866–1,029 ms, median 892 | 394–498 ms, median 422 |
| `load_ms` | 775–876, median 798 | 331–371, median 344 |
| idle peak | 89 MiB | 90 MiB |
| backfill: batch p50 / peak | 5.03 s / 117 MiB | 5.18 s / 119 MiB |
| during: query p50 / p95 / p99 / max | 94 / 250 / 323 / 487 ms | 93 / 250 / 294 / 331 ms |
| during: peak | 114 MiB | 121 MiB |
| max: batch p50 / peak | 75.1 s / 117 MiB | 81.0 s / 120 MiB |
| retrieval: top-1 / MRR | 14/18 / 0.823 | 14/18 / 0.823 (the same ranks for every query) |
| image | 178.7 MB | 179.2 MB (178.4 MB before the licence files were added) |
| server binary in the image | 1,116,400 B | 856,936 B |

The start-up gain is SHA-256: sha2 0.10 ran in software on arm64, 0.11 uses the CPU's SHA2 instructions. On a
macOS build the same change took `load_ms` from 806–846 to 342–373. Nothing else in the request path changed, and
the vectors are byte-for-byte the same (30 answers compared). The load differences are run-to-run noise; the
scenarios were run again, alternating the images:

| Repeat | 0.2.0 | 0.3.0 |
|---|---|---|
| backfill: batch p50 / peak | 5.13 s / 118 MiB | 4.97 s / 123 MiB |
| max: batch p50 / peak | 77.1 s / 113 MiB | 79.7 s / 118 MiB |

and the engine alone, `embedblaze --bench` in a fresh container (`--read-only --memory 192m`), twice each in the
order 0.2.0, 0.3.0, 0.3.0, 0.2.0:

| `--bench` | 0.2.0 | 0.3.0 |
|---|---|---|
| one query, p50 / p95 | 6.0 / 10.6 ms, 5.5 / 6.8 ms | 5.6 / 7.0 ms, 5.5 / 6.7 ms |
| 32 passages of ~300 tokens, p50 | 5.45 s, 5.19 s | 5.29 s, 5.23 s |
| peak after 64 × 512 tokens | 107, 109 MiB | 110, 108 MiB |

The final 0.3.0 image (licence files added, body.onnx hashed before it is loaded), measured again: start to ready
402–437 ms over 8 starts (median 420), `load_ms` 326–362, idle peak 88–89 MiB, during: query p50 / p95 90 / 257 ms
with peak 112 MiB, retrieval 14/18 / 0.823, and vectors byte-for-byte those of 0.2.0.

### Release profile

The image's binary (`--no-default-features --features load-dynamic`, linux/arm64, Rust 1.100.1), built with each
profile in the pinned Rust image:

| Profile | Size | Kept? |
|---|---|---|
| `lto = false`, `codegen-units = 16` (Cargo's default) | 1,397,464 B | no |
| `lto = true`, `codegen-units = 1` (0.2.0) | 1,116,400 B | yes |
| + `strip = true` | **856,936 B** | **yes**: symbols aren't needed; panics are logged by file and line, which survive stripping |
| + `panic = "abort"` | 791,400 B | **no**: a panic while answering must be a 500 and the process must serve on; `abort` ends the process |

The binary is 1 MB of a 178 MB image (model files 141 MB, ONNX Runtime 25 MB), so the profile matters for neatness,
not for pull time. The speed of a request is ONNX Runtime's, which the profile doesn't touch.

## From the 0.2.0 run

0.1.0 is the previous release under the same load. Never OOM-killed.

| Scenario | 0.1.0 | 0.2.0 |
|---|---|---|
| idle after start, peak | 88–121 MiB | 87–90 MiB |
| max, peak | 115 MiB | 117 MiB |
| backfill, peak / batch p50 | 116 MiB / 4.8 s | 116 MiB / 4.8 s |
| during, query p50 / p95 / max | 622 / 1,742 / 1,926 ms; 43 of 64 queries timed out | 85 / 250 / 295 ms, 0 failed (`--cpus 1`: 95 / 255 / 311 ms) |
| during, peak | 157 MiB | 117–122 MiB |
| storm, queries answered / 503 or timed out | 268 / 1,217 | 11,682 / 0 (`--cpus 1`), p95 174 ms |
| storm, backfill batches done in 120 s | 25 | 9 (queries take the engine; passages still get a turn every 250 ms) |
| memory attack (8 clients each of 130,000-string bodies, 64 × 512-token batches, slow readers, half-sent 512 KB bodies; 45 s), peak / in use | 169 MiB / 156 MiB | 148 MiB / 125 MiB |

With `--cpus 2 -e EMBEDBLAZE_THREADS=2`: backfill batches 3.0 s instead of 5.2 s (p50), queries during the backfill
57 / 160 / 213 ms (p50 / p95 / max), peak 122 MiB.

**linux/amd64** (the same image built for x86-64, run under emulation on the same machine): idle peak 99–104 MiB,
backfill peak 131 MiB, max peak 142 MiB. x86-64 runs ~10–25 MiB above arm64, still within 192 MiB. Speed under
emulation means nothing, so only memory is reported.

**In the process** (`embedblaze --bench`, macOS, release build): one query 4.2 ms p50 / 5.3 ms p95 on 1 thread
(3.6 / 4.2 on 2); 32 passages of ~300 tokens 4.3 s on 1 thread, 2.4 s on 2 (~135 ms and ~75 ms a passage). The
largest request (64 × 512 tokens) takes ~22 s on 1 thread. Tokenizing is not the cost (~60 ms for 64 × 8,000
characters).

## Measure it yourself

```sh
docker build -t embedblaze .
TOKEN=$(openssl rand -hex 32)
docker run -d --name eb --read-only --cap-drop ALL --security-opt no-new-privileges \
  --memory 192m --memory-swap 192m -p 127.0.0.1:18869:8869 -e EMBEDBLAZE_TOKEN="$TOKEN" embedblaze
docker logs eb 2>&1 | grep ready                                   # load_ms
URL=http://127.0.0.1:18869 TOKEN=$TOKEN python3 -I build/loadtest.py during 120
docker exec eb /opt/embedblaze/embedblaze --memory-peak            # bytes
docker rm -f eb
docker run --rm --read-only --memory 192m --memory-swap 192m embedblaze /opt/embedblaze/embedblaze --bench
```

Use a fresh container per scenario: `memory.peak` only goes up.
