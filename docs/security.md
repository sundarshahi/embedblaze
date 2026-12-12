# Security

How to report a vulnerability: [SECURITY.md](../SECURITY.md).

## Threat model

embedblaze is meant to run **on a private network, beside the application that calls it**. The application holds the
token. The texts it sends may be private (customer documents, support tickets), so they must never leave the request.

| Who | What they can do |
|---|---|
| a caller with the token | embed texts: spend CPU, within the queue bounds below |
| anyone who can reach the port, without the token | read `/health` and `/metrics` (`/metrics` not with `EMBEDBLAZE_METRICS_TOKEN` set), hold connection slots for up to about 7 s each, nothing else |
| anyone else | nothing: the port is not reachable |

### What it defends

- **Texts stay private.** No text, vector or token is ever written to a log, an error answer or `/metrics`. A log
  line has counts only: route, kind, status, number of texts, characters, tokens, milliseconds. A panic is logged by
  source line only, because a panic message can quote its input. `tests/server.rs` checks the logs of a full run for
  the texts it sent.
- **The token.** Required, 32+ characters, or the process exits before loading anything. Compared in constant time
  (the time depends on the token's length only). Checked before the body is read, so a request without it costs no
  model time and no body memory.
- **Bounded memory and CPU.** Every queue and buffer has a limit: at most `EMBEDBLAZE_MAX_CONNECTIONS` connections
  (a flood beyond is answered 503 by a helper thread, so the accept loop never stalls), at most
  `EMBEDBLAZE_MAX_PENDING` bodies of at most 512 KB, at most 64 texts parsed per body (the 65th ends the parse, so a
  body of 130,000 tiny strings never becomes 130,000 strings), one 512-token forward pass at a time. Deadlines on the
  head (5 s), the body (10 s) and the answer (10 s) cut slow clients off. Under the 0.2.0 review's memory attack the
  container peaked at 148 MiB of a 192 MiB limit ([benchmarks.md](benchmarks.md)).
- **Hostile input.** Malformed HTTP, odd `Content-Length`s, chunked bodies, bare-LF heads, huge headers, non-UTF-8,
  lone surrogates, deep JSON nesting, NUL, long runs of one character, combining marks, RTL and zero-width
  characters are tested and answered 4xx or embedded, never a crash. The HTTP, JSON and tokenizer parsers are fuzzed
  (cargo-fuzz, AddressSanitizer). A panic while answering is a 500 and the process serves on.
- **The model can't be swapped.** The three model files are pinned by SHA-256 in the binary and checked at every
  start; a changed file stops the start. body.onnx is hashed before ONNX Runtime parses it, and on Linux loaded
  from the same open file, so a file swapped in after the check is not loaded.
- **A small, locked-down container.** Distroless (no shell, no package manager), non-root (uid 10001), runs with
  `--read-only --cap-drop ALL --security-opt no-new-privileges` and needs no network of its own. Licences and
  notices of everything it ships are in `/opt/embedblaze/licenses`.
- **Supply chain.** Base images pinned by digest; the model, tokenizer and ONNX Runtime downloads pinned by SHA-256;
  Python build tools pinned by hash; crates pinned by `Cargo.lock` and checked by `cargo deny` and `cargo audit`
  in CI; every GitHub Action pinned by commit. Release images are signed and carry build provenance and an SBOM
  (below).

### What it does not defend

- **Connections before the token.** A connection takes a slot before its head (and so its token) is read, and keeps
  it up to `EMBEDBLAZE_HEADER_TIMEOUT_S` (5 s), plus up to 2 s to read and drop what it sent after it is
  answered (so the answer isn't lost to a reset). Someone who can reach the port can keep all slots full by trickling
  heads; callers then get 503 and fall back. Nothing crashes or grows. Every HTTP server that authenticates in HTTP
  has this; the defence is the network. **Publish the port on a private address only, to the callers.**
- **`/health` needs no token, nor does `/metrics` unless `EMBEDBLAZE_METRICS_TOKEN` is set.** They reveal the model
  key, the version and traffic counts, never content. If request counts are sensitive on your network, set
  `EMBEDBLAZE_METRICS_TOKEN` and give it to the scraper.
- **No TLS.** Traffic is plain HTTP. Keep it on the same host or a private network; put a TLS proxy in front if it
  must cross one you don't trust.
- **One token, no rate limit per caller.** Anyone with the token can use the whole engine. The queue bounds keep
  memory flat, not CPU fair between callers.
- **Vectors are not encryption.** An embedding leaks information about its text. Protect stored vectors like the
  texts.

## Verifying a release image

Release images are built by [.github/workflows/release.yml](../.github/workflows/release.yml) on GitHub's runners,
signed with Sigstore keyless signing (cosign), and carry a SLSA build provenance attestation and an SBOM
attestation (CycloneDX) per platform. Check them before you deploy:

```sh
IMAGE=ghcr.io/sundarshahi/embedblaze:0.4.0

# signature: made by this repository's release workflow, for a tag
cosign verify "$IMAGE" \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  --certificate-identity-regexp '^https://github\.com/sundarshahi/embedblaze/\.github/workflows/release\.yml@refs/tags/v'

# build provenance (SLSA): which workflow, commit and runner built it
gh attestation verify "oci://$IMAGE" --repo sundarshahi/embedblaze

# SBOM attestation
gh attestation verify "oci://$IMAGE" --repo sundarshahi/embedblaze --predicate-type https://cyclonedx.org/bom
```

Then deploy by digest (`ghcr.io/sundarshahi/embedblaze@sha256:...`, printed by `cosign verify`), not by tag. The
SBOM files are also attached to each GitHub release.

## Building it yourself

`docker build .` downloads only pinned, checksummed inputs (see the Dockerfile's header), so a local build gets the
same model files; the server checks them at start either way.
