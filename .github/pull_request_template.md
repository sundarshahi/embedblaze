## What and why

<!-- One or two sentences. Link the issue if there is one. -->

## Checklist

- [ ] `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test --release` (with `EMBEDBLAZE_MODEL_DIR`) pass
- [ ] A bug fix comes with a test that fails without it
- [ ] Tests and examples use made-up text only
- [ ] Vectors unchanged (parity tests), or the model key changes and `CHANGELOG.md` says to re-embed
- [ ] API changes update `docs/api.md` and `docs/openapi.yaml`; behaviour changes update `docs/` and `CHANGELOG.md`
- [ ] Memory or latency claims come with the command that measured them
