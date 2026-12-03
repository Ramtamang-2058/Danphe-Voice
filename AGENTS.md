# Repository guidelines

## Project shape

- `crates/danphe-core` — audio types, DSP, VAD, barge-in controller. No network,
  no device I/O.
- `crates/danphe-providers` — STT / LLM / TTS ports and adapters. Network and
  process execution live here.
- `crates/danphe-cli` — the `danphe` binary, cpal audio engine, configuration,
  and the end-to-end pipeline.
- `PLAN.md` — the single progress tracker. Update checkboxes and the commit
  table as work lands. Do not create a second progress file.

## Coding standards

- Rust 2024 edition, MSRV 1.85.
- Keep the audio path allocation-free where practical; do not block in cpal
  callbacks. Use `try_lock` on shared state and degrade gracefully.
- Core DSP and control logic must be deterministic and unit-tested without
  audio hardware or network access.
- Provider traits are the seam for swapping vendors. Do not call a specific
  vendor SDK from the core crate.
- Errors: `thiserror` in libraries, `anyhow` only in the binary.
- Logging: `tracing` with `info` for lifecycle, `debug` for per-turn detail,
  `trace` for per-frame detail. Never log API keys or raw audio.
- Public items get a short doc comment explaining intent, not implementation.
- No `unwrap()`/`expect()` in runtime paths. Tests may use them.
- No secrets in the repository. Local overrides go in ignored files.

## Formatting and verification

```bash
cargo fmt --all
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo run -p danphe-cli -- selftest
```

All four must pass before a milestone commit.

## Commit style

Conventional Commits, present tense, scoped by area:

```
feat(core): add adaptive energy VAD
fix(cli): flush playback on barge-in
docs(plan): mark M1 complete
test(core): cover stale turn cancellation
```

Commit at each meaningful milestone. Update `PLAN.md` in the same commit as the
work it tracks. Push to `origin/main` only after the verification suite passes.
