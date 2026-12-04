# Danphe Voice — First Prototype Plan

Status: **in progress**
Owner: Danphe Voice
Last updated: 2026-12-04

This file is the single source of truth for scope, progress, and commit tracking.
It is updated as each milestone is completed.

---

## 1. Goal

Build a real-time, **full-duplex** voice front-desk agent ("call agent") in Rust.

Core behaviours:

1. Microphone capture is **always on**, including while the agent is speaking.
2. Agent speech is **interruptible** after sustained user speech (barge-in).
3. Echo cancellation, noise gating, and VAD run before speech-to-text.
4. STT, LLM, and TTS are **provider-agnostic** behind traits.
5. No hosted account required. The default adapters talk to any
   OpenAI-compatible local server (Whisper, Ollama/llama.cpp/vLLM, Piper), and
   an optional hosted OpenAI mode provides premium STT/LLM/TTS quality.
6. The same pipeline can later be attached to telephony (SIP/WebRTC) through a
   transport trait; the prototype runs on local audio devices.

Non-goals for the first prototype:

- Production-grade telephony/SIP integration.
- A trained full-duplex speech model (e.g. Moshi). The prototype uses the
  STT → LLM → TTS pipeline with barge-in control.
- Cloud deployment, auth, multi-tenant persistence.
- Custom wake-word training.

---

## 2. Technical decisions

| Area | Decision | Why |
| --- | --- | --- |
| Language | Rust 2024 edition | Real-time safety, no GC pauses, strong typing |
| Workspace | 3 crates: `danphe-core`, `danphe-providers`, `danphe-cli` | Clean dependency boundaries |
| Audio I/O | `cpal` | Cross-platform, low-latency, native devices |
| Pipeline rate | 16 kHz mono internally | Standard for VAD/STT, keeps CPU low |
| Resampling | Streaming linear resampler (replaceable) | Small, deterministic, no C deps |
| AEC | NLMS adaptive filter baseline behind `EchoCanceller` trait | Pure Rust, no system deps; swap for WebRTC AEC3 later |
| Noise | Adaptive noise gate + high-pass behind `Denoiser` trait | Real-time safe; RNNoise/DeepFilterNet can be added |
| VAD | Adaptive-energy VAD with onset/offset hysteresis behind `VoiceActivityDetector` | No model download needed for prototype; Silero can replace it |
| Barge-in | `FullDuplexController` with turn generations + cancellation tokens | Testable, deterministic policy |
| Providers | Trait-based ports; HTTP adapters use OpenAI-compatible APIs | Works with local/self-hosted stacks, no vendor lock-in |
| Config | TOML via `serde` | Human-editable, environment-overridable later |
| Tests | Unit tests for DSP/controller, integration `selftest` with mock providers | Fast CI without audio hardware or network |

### Full-duplex policy (initial thresholds)

- Keep capture, VAD, and STT running during playback.
- While the agent speaks:
  - Speech shorter than `barge_in_ms` (default 500 ms) is treated as a
    backchannel and ignored (optionally ducked later).
  - Sustained speech at or above `barge_in_ms`, or a partial transcript with
    at least `barge_in_words` words, interrupts the turn.
- On interruption:
  1. Increment the turn generation (invalidates in-flight work).
  2. Signal the cancellation token.
  3. Flush the playback queue.
  4. Return to listening and accept the new utterance.

---

## 3. Repository layout

```
.
├── Cargo.toml                  # workspace
├── Cargo.lock
├── PLAN.md                     # this tracker
├── README.md
├── .gitignore
├── rust-toolchain.toml
├── rustfmt.toml
├── .clippy.toml
├── config/
│   └── default.toml
├── docs/
│   └── architecture.md
├── crates/
│   ├── danphe-core/            # audio types, DSP, VAD, controller
│   ├── danphe-providers/       # STT / LLM / TTS ports + adapters
│   └── danphe-cli/             # binary: run, devices, selftest
└── .github/workflows/ci.yml
```

---

## 4. Milestones

### M0 — Plan and repository hygiene
- [x] Clone `Danphe-Voice` into `voice_model/`
- [x] Create this plan as the single tracking file
- [x] Commit plan as the first commit (`4b4acb9`)
- [x] Add `.gitignore`, toolchain, formatting/lint config
- [x] Add workspace skeleton and CI (`cargo check` passing)

### M1 — `danphe-core`: audio and DSP primitives
- [x] `AudioBuffer`, `AudioFormat`, fixed-rate 16 kHz pipeline types
- [x] Streaming linear resampler with tests
- [x] `EchoCanceller` trait + NLMS baseline + tests
- [x] `Denoiser` trait + adaptive gate/high-pass + tests
- [x] `VoiceActivityDetector` trait + adaptive energy VAD + tests (21 core tests passing)

### M2 — `danphe-core`: full-duplex controller
- [x] Turn generations, cancellation token, playback command types
- [x] `FullDuplexController` state machine (listening/thinking/speaking)
- [x] Barge-in policy with backchannel handling
- [x] Deterministic tests for overlap scenarios (31 core tests passing)

### M3 — `danphe-providers`: provider ports and adapters
- [x] `Stt` trait + OpenAI-compatible HTTP adapter + whisper.cpp adapter + mock
- [x] `Llm` trait + OpenAI-compatible chat adapter + mock
- [x] `Tts` trait + OpenAI-compatible speech adapter + command/Piper adapter + mock
- [x] WAV encode/decode helpers, timeouts, cancellation-aware errors
- [x] Unit tests for request/response shaping and mocks (14 provider tests passing)

### M4 — `danphe-cli`: real-time application
- [x] TOML config loading and validation
- [x] cpal capture/playback engine with always-on capture
- [x] Reference signal routed into AEC from playback callback
- [x] Utterance segmentation and turn worker with cancellation
- [x] `danphe devices`, `danphe selftest`, `danphe run`
- [x] Mock providers need no network; `selftest` needs no hardware

### M5 — Documentation, verification, and first release
- [x] `README.md` with local-stack quickstart (Whisper + Ollama + Piper)
- [x] `docs/architecture.md` with data flow and swap points
- [x] Example config for a front-desk agent
- [x] `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test`
- [x] `cargo run -p danphe-cli -- selftest` passes
- [x] Final commit and push to `origin/main`

### M6 — Premium hosted OpenAI mode
- [x] `config/openai.toml` with balanced `gpt-4o-mini-transcribe`,
  `gpt-4.1-mini`, and `gpt-4o-mini-tts` models
- [x] `${ENV_VAR}` expansion for API keys so secrets stay out of tracked files
- [x] Optional STT `language` and `prompt` hints for English/Nepali calls
- [x] Ignored `config/openai.local.toml` override for a local key
- [x] README and architecture notes for the hosted mode
- [x] Verification suite and selftest after the change
- [x] Prevent pre-playback barge-in from cancelling hosted replies
- [x] Decode streaming WAV headers returned by OpenAI TTS
- [x] Default hosted mode to half-duplex and add a PipeWire AEC run path

---

## 5. Verification checklist

Run before every milestone commit:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
```

Prototype acceptance:

```bash
cargo run -p danphe-cli -- selftest
```

Acceptance criteria:

- [x] Selftest simulates user speech during agent playback and reports barge-in.
- [x] Selftest proves short backchannels do **not** interrupt.
- [x] Selftest proves stale turns are discarded by generation checks.
- [x] `danphe devices` lists audio devices on a machine with ALSA/PulseAudio.
- [x] `danphe run --mock` starts, stays listening, and shuts down cleanly.

---

## 6. Commit tracking

| # | Scope | Commit | Status |
| --- | --- | --- | --- |
| 1 | Plan and repository hygiene | `551d372` | complete |
| 2 | Core audio/DSP | `17ecddb` | complete |
| 3 | Full-duplex controller | `985c492` | complete |
| 4 | Providers | `471fec1` | complete |
| 5 | CLI app | `19bc2a1` | complete |
| 6 | Docs and verification | `5892fa7` | complete |
| 7 | Hosted OpenAI mode | `e004f96` | complete |
| 8 | Hosted playback fix | `9a463b0` | complete |
| 9 | Hosted half-duplex/AEC | `14e4d57` | complete |

---

## 7. Risks and follow-ups

- **AEC quality:** NLMS is a baseline. Noisy rooms and speakerphone audio will
  need WebRTC AEC3 (or SpeexDSP) behind the same trait.
- **VAD quality:** Energy VAD is sensitive to noise. Add Silero VAD
  (`ort`/ONNX) behind `VoiceActivityDetector` for production.
- **Latency budget:** TTS chunking/streaming is required to keep first-audio
  latency low. Current prototype synthesizes whole replies.
- **Cancellation:** Network requests are not aborted mid-flight in the first
  prototype; stale results are discarded via turn generations. Add streaming
  cancellation next.
- **Telephony:** SIP/RTP/WebRTC transport is a trait stub. The local audio
  engine is the reference implementation.
- **Licence:** to be confirmed with the repository owner.
