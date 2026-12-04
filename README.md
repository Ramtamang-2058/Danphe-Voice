# Danphe Voice

Danphe Voice is a real-time, full-duplex voice front-desk agent written in
Rust. The microphone stays open while the agent is thinking or speaking, short
backchannels are ignored, and sustained user speech barges in and clears the
playback queue.

The prototype is local-first and provider-agnostic. Speech-to-text,
language-model, and text-to-speech adapters sit behind traits, so the same
pipeline works with local OpenAI-compatible servers, whisper.cpp, Ollama, Piper,
or deterministic mocks. A hosted OpenAI mode is included for premium quality,
but no hosted vendor account is required.

## Current status

- Always-on microphone capture during playback.
- Echo cancellation, noise gating, and adaptive energy VAD.
- Utterance segmentation with pre-roll, minimum duration, and maximum duration.
- Full-duplex barge-in: sustained speech interrupts the agent; short
  backchannels do not.
- Cooperative cancellation and stale-turn rejection.
- Local audio devices through cpal, with device listing.
- Mock mode and a hardware-free end-to-end selftest.
- Optional premium hosted mode: OpenAI transcription, chat, and speech.

The project is still a prototype. The built-in AEC and VAD are deliberately
small baselines, not production speech models. See
[docs/architecture.md](docs/architecture.md) for the data flow, threading model,
and extension points.

## Requirements

- Rust 1.85 or newer.
- A platform audio backend supported by cpal: ALSA/PulseAudio/PipeWire on Linux,
  CoreAudio on macOS, or WASAPI on Windows.
- A microphone and speakers or headphones.

No model downloads or network services are needed for `selftest` or
`run --mock`.

## Quick start

Build and check the audio side first:

```bash
cargo build
cargo run -p danphe-cli -- devices
```

Run the hardware-free full-duplex checks:

```bash
cargo run -p danphe-cli -- selftest
```

Start the agent with deterministic mock providers against real audio devices:

```bash
cargo run -p danphe-cli -- run --mock
```

Press `Ctrl-C` to shut down. `--mock` replaces STT, LLM, and TTS with mocks; it
does not replace the audio hardware.

Use a different config file with:

```bash
cargo run -p danphe-cli -- run --config path/to/config.toml
```

## CLI

```text
danphe run [--config <PATH>] [--mock]
danphe devices
danphe selftest
```

- `run` starts the always-on runtime.
- `devices` lists input and output devices and marks the platform defaults.
- `selftest` runs pipeline, backchannel, barge-in, simultaneous-start, and
  stale-turn/playback-flush checks without audio hardware or network access.

Set `RUST_LOG=debug` for per-turn and VAD detail:

```bash
RUST_LOG=debug cargo run -p danphe-cli -- run --mock
```

## Configuration

The default file is [config/default.toml](config/default.toml). It uses mock
providers and is ready to run. [config/openai.toml](config/openai.toml) is the
premium hosted alternative. Device names come from `danphe devices`; use the
exact name, or `"default"`.

`audio.sample_rate` is the internal pipeline rate (16 kHz by default), not the
device rate. The audio engine resamples between the device rate and the pipeline
rate automatically.

### Agent and full-duplex settings

```toml
[agent]
name = "Danphe Front Desk"
system_prompt = "You are a concise front-desk officer."
max_history_messages = 20
temperature = 0.2
max_tokens = 160

[full_duplex]
voice_threshold = 0.012
vad_silence_ms = 700
denoise_enabled = true
noise_gate_snr_db = 6.0
echo_cancellation_enabled = true
echo_filter_ms = 32
echo_delay_ms = 0
barge_in_enabled = true
barge_in_during_thinking = true
barge_in_ms = 500
barge_in_words = 3
double_start_window_ms = 350
backchannel_max_ms = 250
min_utterance_ms = 300

[audio]
input_device = "default"
output_device = "default"
sample_rate = 16000
frame_ms = 20
pre_roll_ms = 300
max_utterance_ms = 20000
playback_volume = 1.0
```

Important knobs:

| Key | Default | Effect |
| --- | --- | --- |
| `voice_threshold` | `0.012` | Linear RMS floor for speech; raise it in noisy rooms. |
| `vad_silence_ms` | `700` | Silence after speech before an utterance is finalized. |
| `min_utterance_ms` | `300` | Utterances shorter than this are discarded. |
| `barge_in_enabled` | `true` | Allow speech to interrupt playback. Hosted configs disable this unless an external AEC is active. |
| `barge_in_ms` | `500` | Sustained speech duration that interrupts the agent. |
| `barge_in_during_thinking` | `true` | Allow speech to cancel a turn before playback. Set `false` for slow hosted providers so replies are not cancelled into silence. |
| `backchannel_max_ms` | `250` | Speech shorter than this is treated as a backchannel. |
| `barge_in_words` | `3` | Controller threshold for partial transcripts; reserved until streaming STT is wired. |
| `double_start_window_ms` | `350` | User speech this soon after the agent starts yields immediately. |
| `pre_roll_ms` | `300` | Audio retained before VAD onset so the first word is not clipped. |
| `max_utterance_ms` | `20000` | Hard cap on one utterance. |
| `echo_filter_ms` | `32` | NLMS adaptive filter length. |
| `echo_delay_ms` | `0` | Extra reference delay for speaker/device latency. |
| `noise_gate_snr_db` | `6.0` | Gate threshold above the adaptive noise floor. |

The VAD hangover is intentionally tiny. End-of-utterance silence is tracked by
the runtime, so barge-in decisions use the real speech duration rather than
hangover padding.

### Local STT

Any OpenAI-compatible transcription server works. The adapter posts to
`<base_url>/audio/transcriptions` and expects a JSON `{ "text": ... }`
response:

```toml
[stt]
provider = "openai_compatible"  # "openai" is also accepted
base_url = "http://127.0.0.1:8000/v1"
api_key = ""
model = "whisper-1"
# Optional ISO-639-1 hint; omit for automatic language detection.
language = "en"
# Optional short vocabulary hint. Leave unset if a model echoes prompts.
# prompt = "Danphe, appointment."
timeout_secs = 15
```

For a whisper.cpp server, point `base_url` at the server root without the
`/inference` path; the adapter appends it:

```toml
[stt]
provider = "whisper_cpp"        # "whisper-cpp" is also accepted
base_url = "http://127.0.0.1:8080"
language = "en"
timeout_secs = 15
```

### Local LLM

Ollama, llama.cpp server, vLLM, and other OpenAI-compatible chat servers work.
The adapter posts to `<base_url>/chat/completions`:

```toml
[llm]
provider = "openai_compatible"
base_url = "http://127.0.0.1:11434/v1"
api_key = ""
model = "qwen2.5:7b"
timeout_secs = 30
```

### Local TTS

An OpenAI-compatible speech server must return WAV audio from
`<base_url>/audio/speech`:

```toml
[tts]
provider = "openai_compatible"
base_url = "http://127.0.0.1:8001/v1"
api_key = ""
model = "tts-1"
voice = "alloy"
timeout_secs = 20
```

Alternatively, run a local command such as Piper. The adapter creates a temporary
WAV path, substitutes `{output}` and `{text}` in the arguments, optionally writes
the reply to stdin, then decodes the WAV:

```toml
[tts]
provider = "command"
program = "piper"
args = [
  "--model", "/models/en_US-lessac-medium.onnx",
  "--output_file", "{output}",
]
feed_stdin = true
timeout_secs = 20
```

If `feed_stdin = false`, at least one argument must contain `{text}`.

API keys are optional for local servers and are never logged. Any `api_key`
value of the form `${ENV_VAR}` is resolved from the environment at startup, so
keys never need to be committed.

### Hosted OpenAI (premium mode)

[config/openai.toml](config/openai.toml) uses OpenAI for all three stages:

| Stage | Model | Notes |
| --- | --- | --- |
| STT | `gpt-4o-mini-transcribe` | Fast, prompt-guided multilingual transcription. Swap to `gpt-4o-transcribe` for maximum accuracy. |
| LLM | `gpt-4.1-mini` | Fast, low-temperature, one-sentence spoken replies. Swap to `gpt-4o` for maximum quality. |
| TTS | `gpt-4o-mini-tts` | Natural voice; `voice = "marin"` by default. |

The pipeline is sequential and non-streaming, so reply latency is roughly
STT + LLM + TTS. The defaults favor the fast models; `max_tokens = 80` and the
one-sentence prompt keep both the LLM and TTS short. The hosted config sets
`barge_in_during_thinking = false`, so a detected noise or repeat while the
reply is still being generated cannot cancel the turn before it speaks. It also
sets `barge_in_enabled = false`: the built-in NLMS canceller cannot reliably
separate open-speaker echo from the caller, and self-echo otherwise truncates
replies to the first syllable. For minimum time-to-first-audio, streaming LLM
and chunked TTS are the next architectural step. The STT `prompt` is
intentionally unset because some transcription models echo a long prompt back
as the transcript.

Provide the key through the environment and run:

```bash
export OPENAI_API_KEY="sk-..."
./scripts/run-openai.sh
```

For barge-in on open speakers, run through PipeWire's WebRTC echo canceller
(requires `pactl` and `module-echo-cancel`):

```bash
./scripts/run-openai-aec.sh
```

For a local-only key file, copy the config to `config/openai.local.toml`
(ignored by git) and put the literal key in the three `api_key` fields. To pin
one language, set `language = "en"` or `language = "ne"` under `[stt]`; leave it
commented out to let the model detect the language per utterance.

Never commit a key. If a key is pasted into a chat, issue, or log, rotate it.

Set `OPENAI_API_KEY` in your shell profile or a local secret manager rather than
in a tracked file.

## How barge-in works

While the agent is speaking:

1. Capture and VAD continue to run.
2. Speech shorter than `backchannel_max_ms` is a backchannel. It is ignored and
   the agent keeps speaking.
3. Sustained speech at or above `barge_in_ms` interrupts the turn. The
   controller also supports a partial-transcript word threshold
   (`barge_in_words`), reserved for streaming STT.
4. The active turn is cancelled, playback is flushed, the controller returns to
   listening, and the user's in-progress utterance is kept.
5. When the user stops, a new turn starts. Late events from the cancelled turn
   are discarded by turn id.

Open speakers are supported, but the built-in NLMS canceller is only a
baseline. Hosted mode therefore runs half-duplex by default. For full-duplex
barge-in on speakers, use `scripts/run-openai-aec.sh`, which routes the app
through PipeWire's WebRTC echo canceller and enables barge-in.

## Troubleshooting

**No default input device**

Run `danphe devices`. If no input device is listed, check the OS audio backend
and permissions. If a device exists but is not the default, set its exact name:

```toml
[audio]
input_device = "HDA Intel PCH, ALC3223 Analog"
```

**The agent interrupts itself**

Hosted mode defaults to half-duplex to avoid this. If you enabled barge-in with
open speakers, use `scripts/run-openai-aec.sh` or headphones. You can also lower
`playback_volume`, increase `echo_filter_ms`, or raise `barge_in_ms`. The
built-in NLMS canceller is a baseline and works best with a stable speaker path.

**The agent does not hear quiet speech**

Lower `voice_threshold`, raise `noise_gate_snr_db`, or disable
`denoise_enabled` temporarily. Check `RUST_LOG=debug` output for VAD energy and
SNR values.

**Turns are cut off**

Raise `vad_silence_ms` or `max_utterance_ms`. Lower `min_utterance_ms` if short
replies are being discarded.

## Testing

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo run -p danphe-cli -- selftest
```

The workspace tests cover DSP, resampling, AEC, VAD, the barge-in controller,
provider request/response shaping, config validation, playback, and the turn
pipeline. The selftest adds end-to-end full-duplex scenarios with mocks.

## Architecture

See [docs/architecture.md](docs/architecture.md) for:

- crate boundaries and dependency direction;
- microphone and playback callback data flow;
- the runtime loop and turn lifecycle;
- barge-in, backchannel, and simultaneous-start sequences;
- provider seams and future transport work.

## Limitations

- NLMS AEC and energy VAD are baselines; noisy or speakerphone audio will need
  stronger implementations behind the same traits.
- TTS is synthesized as a whole reply; streaming TTS and streaming LLM output
  are follow-ups.
- Network requests are not aborted mid-flight; stale results are discarded.
- Telephony/SIP/WebRTC transport is not implemented yet.
- No wake word; the prototype is always listening while `run` is active.
