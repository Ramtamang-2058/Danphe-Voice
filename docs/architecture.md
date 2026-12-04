# Architecture

This document describes the Danphe Voice prototype implemented through the CLI
milestone. It covers the audio path, runtime loop, turn lifecycle, barge-in
policy, provider seams, and the places intended for future replacement.

## Design goals

- Keep the microphone open while the agent is thinking or speaking.
- Make interruption decisions deterministic and testable without audio hardware.
- Keep speech-to-text, language-model, and text-to-speech providers behind
  narrow traits so local stacks and future vendors can be swapped.
- Keep the core crate free of network, process, and device I/O.
- Prefer a small number of explicit threads and channels over a framework.

## Crate boundaries

```text
danphe-cli
  ├── danphe-providers
  │     └── danphe-core
  └── danphe-core
```

| Crate | Responsibilities | Must not depend on |
| --- | --- | --- |
| `danphe-core` | Audio types, resampling, AEC, denoising, VAD, turn ids, cancellation, barge-in controller | Network, process execution, cpal, config files |
| `danphe-providers` | STT/LLM/TTS traits, HTTP and command adapters, WAV helpers, mocks | cpal, runtime state, CLI config |
| `danphe-cli` | Config loading, cpal engine, playback queue, runtime loop, turn worker, CLI commands, selftest | A specific provider implementation in the core path |

The dependency direction is one-way. Provider traits are the seam between the
application and vendor adapters; DSP traits are the seam between the runtime and
better audio algorithms.

## Audio data flow

```text
Microphone
  │
  ▼
cpal input callback (device rate, device channels)
  │  downmix to mono
  │  AEC process
  │  resample to pipeline rate
  ▼
mic channel ───────────────────────────────┐
                                           │
                                           ▼
                                     Runtime loop
                                           │
                    frame assembly ────────┤
                                           │
                    optional noise gate    │
                                           │
                    pre-roll ring          │
                                           │
                    energy VAD             │
                                           │
                    barge-in controller    │
                                           │
                    utterance capture      │
                                           │
                    finalize -> TurnId     │
                                           ▼
                                  ConversationEngine
                                           │
                                  worker thread per turn
                                           │
                              STT -> LLM -> TTS
                                           │
                                  TurnEvent::Audio
                                           │
                                           ▼
                                   PlaybackHandle
                                  (output-rate queue)
                                           │
                                           ▼
cpal output callback
  │  fill mono buffer from queue
  │  resample mono to pipeline rate
  │  push reference into AEC
  │  write mono to all output channels
  ▼
Speakers / headphones
```

The internal pipeline rate defaults to 16 kHz. Device rates can differ on either
side; the input callback resamples up or down to the pipeline rate, and the
playback queue resamples TTS audio to the output device rate. The AEC reference
is taken from the actual output signal and resampled back to the pipeline rate.

### Input callback

Implemented in `crates/danphe-cli/src/audio_io.rs`.

1. The cpal raw input callback receives device-native samples.
2. Samples are downmixed to mono.
3. The shared echo canceller processes the mono frame using the reference signal
   accumulated by the output callback.
4. A streaming linear resampler converts the frame to the pipeline rate.
5. The frame is sent to the runtime with `try_send`, so the callback never
   blocks on the runtime loop.

### Output callback

1. The callback asks `PlaybackHandle::fill` to fill a mono buffer at the output
   device rate.
2. That mono buffer is resampled to the pipeline rate and pushed into the shared
   echo canceller as the reference signal.
3. The mono buffer is replicated across the output channels and converted to the
   device sample format.

`PlaybackHandle::fill` uses `try_lock`. If the runtime is holding the playback
lock while enqueueing, the callback emits silence for that buffer rather than
blocking. The reference path therefore sees silence for that buffer, which is
safe but can reduce cancellation quality for the affected frames.

### Why playback starts after the engine

The output device rate is only known after querying the selected output device.
`AudioEngine::start` therefore returns `(AudioEngine, PlaybackHandle,
Receiver<PlaybackEvent>)`:

- `AudioEngine` owns the running cpal streams.
- `PlaybackHandle` is the queue shared with the output callback.
- The receiver delivers `Started` and `Finished` events to the runtime.

The output callback is the only consumer of the queue; the runtime only produces
audio and observes playback events.

## Runtime loop

Implemented in `crates/danphe-cli/src/runtime.rs`.

The main runtime thread selects over four channels:

| Channel | Producer | Purpose |
| --- | --- | --- |
| `mic_rx` | Input callback | Pipeline-rate mono audio chunks |
| `turn_rx` | Turn workers | Stage, transcript, reply, audio, failure, cancellation |
| `playback_rx` | Output callback | Playback started and finished events |
| `shutdown` | Ctrl-C handler | Cooperative shutdown |

Incoming microphone chunks are appended to `pending` and split into fixed
`frame_ms` frames. Each frame goes through:

1. Optional noise gate.
2. Pre-roll ring update.
3. VAD processing.
4. Controller decision.
5. Capture update or finalization.

The controller sees VAD events before the runtime updates the capture. That
ordering lets a barge-in interrupt the current turn before the new utterance is
appended.

### Utterance segmentation

A `Capture` holds:

- accumulated samples, including pre-roll;
- `speech_ms`, accumulated while VAD reports speech;
- `silence_ms`, accumulated while VAD reports silence.

On VAD onset, the runtime starts a capture seeded with the pre-roll ring. This
prevents clipping the first syllable. Speech continues to accumulate until one
of these conditions:

- `silence_ms >= vad_silence_ms`: end of utterance;
- duration reaches `max_utterance_ms`: force finalization;
- a barge-in or backchannel decision discards or preserves the capture as
  described below.

An utterance shorter than `min_utterance_ms` is discarded. An utterance that
finalizes while the agent is still active is also discarded if it did not
already trigger barge-in.

The VAD hangover is configured to zero (one frame internally), so barge-in
duration is based on real speech rather than padding. End-of-utterance silence is
tracked separately by the runtime.

## Turn lifecycle

```text
Idle
  │
  │ VAD onset -> capture
  │ silence >= vad_silence_ms && speech_ms >= min_utterance_ms
  ▼
Thinking (controller)
  │
  │ worker: STT -> LLM -> TTS
  │
  ├── TurnEvent::Audio -> PlaybackHandle::begin_turn + enqueue
  │       │
  │       ▼
  │   Speaking (controller, after PlaybackEvent::Started)
  │       │
  │       └── PlaybackEvent::Finished -> Idle
  │
  ├── TurnEvent::NoSpeech / Failed / Cancelled -> Idle
  │
  └── barge-in -> cancel + flush -> Idle (capture continues)
```

`ConversationEngine::start_turn` spawns one worker thread per accepted turn. The
worker runs the synchronous `execute_turn` pipeline:

1. STT on the captured `AudioBuffer`.
2. Build a chat request from the system prompt, trimmed history, and new user
   transcript.
3. LLM completion.
4. TTS synthesis.
5. Send `TurnEvent::Audio` to the runtime.

Progress is reported through `TurnObserver` as stage, transcript, and reply
events. Cancellation is cooperative: providers check the `CancelToken` before
and after blocking operations. Network requests are not aborted mid-flight in
this prototype, but their results are discarded through turn ids.

The runtime adds the user transcript and assistant reply to history before
queueing playback and trims history to `agent.max_history_messages`.

## Barge-in and backchannels

Implemented in `crates/danphe-core/src/controller.rs` and wired in
`runtime.rs`.

The controller tracks agent activity (`Idle`, `Thinking`, `Speaking`) and user
speech duration. It emits one of:

- `None`: continue.
- `Backchannel`: short user acknowledgement; keep the agent speaking.
- `Interrupt`: cancel the active turn.

### Sustained speech

When the user has been speaking for at least `barge_in_ms`:

1. The controller returns `Interrupt { turn, reason: SustainedSpeech }`.
2. The runtime cancels the active worker's token.
3. The playback queue is flushed.
4. The controller returns to listening.
5. The in-progress capture is preserved.
6. When the user stops, finalization starts a new turn.

Any late `TurnEvent` from the cancelled worker is ignored because the runtime's
active turn no longer matches.

### Backchannel

Speech at offset with duration up to `backchannel_max_ms` is reported as a
backchannel. The runtime discards the capture and leaves playback running. The
current implementation does not duck the agent volume for backchannels.

### Simultaneous start

If user speech starts within `double_start_window_ms` of the agent starting to
think or speak, the controller interrupts immediately with
`InterruptReason::SimultaneousStart`. This avoids the agent talking over a user
who started at the same time.

When `barge_in_during_thinking = false`, user speech cannot cancel a turn until
`PlaybackEvent::Started` moves the controller into `Speaking`. This keeps a slow
hosted STT/LLM/TTS chain from being interrupted into silence by background
noise or a repeated prompt. Sustained speech still barges in as soon as playback
starts.

Open-speaker echo can look exactly like a simultaneous start: the microphone
hears the agent's first syllable and the controller yields after ~100 ms. The
hosted config therefore disables barge-in by default. `scripts/run-openai-aec.sh`
routes the app through PipeWire's WebRTC echo canceller, disables the built-in
NLMS stage, and re-enables barge-in (`--no-aec --barge-in`).

### Overlap below the threshold

If an utterance finalizes while the controller still considers the agent active,
the runtime discards it as overlap below the barge-in threshold. This prevents
short noises that were not classified as backchannels from starting turns.

## Turn ids and stale work

`TurnClock` issues monotonically increasing `TurnId`s. Turn ids appear in:

- controller activity;
- cancellation and worker events;
- playback queue ownership;
- playback events.

The runtime ignores any event or playback completion whose turn id is not the
currently active turn. This is the main defense against late STT/LLM/TTS results
after a barge-in or a failed turn.

## Provider layer

Implemented in `crates/danphe-providers`.

```rust
pub trait Stt: Send + Sync {
    fn transcribe(&self, audio: &AudioBuffer, cancel: &CancelToken)
        -> Result<Transcript, SttError>;
}

pub trait Llm: Send + Sync {
    fn complete(&self, request: &ChatRequest, cancel: &CancelToken)
        -> Result<ChatResponse, LlmError>;
}

pub trait Tts: Send + Sync {
    fn synthesize(&self, text: &str, cancel: &CancelToken)
        -> Result<AudioBuffer, TtsError>;
}
```

| Adapter | Request target | Notes |
| --- | --- | --- |
| `OpenAiStt` | `<base_url>/audio/transcriptions` | Multipart WAV upload, JSON `{ text }` response |
| `WhisperCppStt` | `<base_url>/inference` | whisper.cpp server, multipart WAV upload |
| `OpenAiLlm` | `<base_url>/chat/completions` | OpenAI-compatible chat shape, non-streaming |
| `OpenAiTts` | `<base_url>/audio/speech` | Requests `response_format = "wav"` and decodes WAV |
| `CommandTts` | Local process | Writes a temporary WAV; supports `{output}` and `{text}` placeholders |
| `MockStt` / `MockLlm` / `MockTts` | In-process | Deterministic scripted responses for tests and `--mock` |

Adapters send a bearer token only when `api_key` is non-empty. The CLI resolves
`${ENV_VAR}` references in `api_key` at startup, so hosted keys stay out of
tracked files; local servers can leave the value empty. All network adapters use
blocking `reqwest` clients because they run on turn worker threads, not on cpal
callbacks.

Configuration maps TOML provider tags to these adapters in
`crates/danphe-cli/src/config.rs`. The `--mock` flag overrides all three
providers regardless of the configured adapters.

## Configuration

`RunConfig` is loaded from TOML, validated, and then used to build the provider
bundle and runtime settings. `config/default.toml` uses mocks;
`config/openai.toml` is the premium hosted configuration and reads its key from
`${OPENAI_API_KEY}`. Contextual `language` and `prompt` hints are forwarded to
OpenAI-compatible transcription requests.

Validation currently checks:

- non-empty system prompt;
- pipeline sample rate between 8 kHz and 96 kHz;
- frame size between 10 ms and 100 ms;
- positive barge-in duration when barge-in is enabled;
- non-negative playback volume.

Device selection accepts `"default"`, an empty string, or an exact device name
(case-insensitive). `danphe devices` prints the names to use.

## Threading and real-time rules

| Thread | Work |
| --- | --- |
| cpal input callback | Downmix, AEC, resample, `try_send` to runtime |
| cpal output callback | Playback fill, reference resample, AEC push, device write |
| Runtime thread | Frame assembly, VAD, controller, capture, turn events |
| Turn worker | Blocking STT, LLM, and TTS calls for one turn |
| Process main | Starts the engine and runs the runtime loop |
| OS signal handler | Sends shutdown through a bounded channel |

Rules followed in callback paths:

- no blocking locks: shared AEC and playback state use `try_lock`;
- no blocking channel sends: input uses `try_send`;
- errors are logged and the callback returns rather than panicking.

The callbacks still allocate small temporary vectors for downmixing,
resampling, and output conversion. Keeping those allocation-free is a future
optimization target, not a current guarantee.

The microphone channel is unbounded. This keeps the input callback from blocking
if the runtime stalls, but a stalled runtime can grow memory. A bounded queue
with an explicit drop policy is a follow-up.

## Testing strategy

- `danphe-core` tests are deterministic and cover resampling, AEC, noise gate,
  VAD, turn ids, cancellation, and controller decisions.
- `danphe-providers` tests cover WAV handling, request/response shaping, command
  configuration, and mock behavior without requiring a server.
- `danphe-cli` tests cover config validation, provider construction, playback
  resampling/events/flush, conversation pipeline events, and audio channel
  conversion.
- `danphe selftest` runs end-to-end scenarios with mock providers and no audio
  hardware: normal pipeline, backchannel, sustained barge-in, simultaneous
  start, and stale-turn/playback flush.
- CI runs formatting, clippy with warnings denied, workspace tests, and the
  selftest.

## Extension points

### Better audio algorithms

Replace implementations behind the existing traits:

- `EchoCanceller` for WebRTC AEC3, SpeexDSP, or a platform canceller;
- `Denoiser` for RNNoise or DeepFilterNet;
- `VoiceActivityDetector` for Silero VAD or a turn-detection model.

The runtime owns the wiring, not the algorithms, so these can change without
touching providers.

### Streaming STT and partial barge-in

The controller already supports `on_partial_transcript` with
`barge_in_words`, but the runtime does not currently feed partial transcripts.
Streaming STT would let the runtime interrupt on words before end-of-utterance.
The duration threshold remains the fallback.

### Streaming LLM and TTS

The current pipeline waits for a full LLM reply and a full TTS waveform before
playback. Streaming would need:

- incremental LLM output delivered to a TTS chunker;
- chunked TTS enqueueing into `PlaybackHandle`;
- cancellation between chunks;
- a playback timeline for `Started`/`Finished` and interruption.

The playback queue already supports multiple enqueues per turn with an
`end_of_turn` flag on the last one.

### Telephony transport

The local audio engine is the reference transport. A future transport trait
would replace cpal with SIP/RTP or WebRTC while keeping the runtime, controller,
and provider pipeline. The transport must expose:

- inbound mono frames at a known rate;
- outbound playback frames;
- an echo reference or a transport-level echo canceller;
- stream lifecycle and shutdown.

## Known limitations

- NLMS AEC is a baseline; speakerphone and noisy rooms need a stronger
  canceller. Hosted mode is half-duplex unless PipeWire AEC is active.
- Energy VAD is sensitive to background noise; a model-based VAD is preferable.
- TTS is whole-reply, not streaming.
- Network requests are not aborted mid-flight; stale results are discarded.
- Partial-transcript barge-in is implemented in the controller but not wired to
  runtime STT.
- The microphone channel is unbounded.
- No SIP/WebRTC transport, wake word, or multi-call handling yet.

## File map

| Path | Contents |
| --- | --- |
| `crates/danphe-core/src/audio/` | `AudioBuffer`, formats, resampler |
| `crates/danphe-core/src/echo.rs` | Echo canceller trait and NLMS baseline |
| `crates/danphe-core/src/denoise.rs` | Noise gate and high-pass denoiser |
| `crates/danphe-core/src/vad.rs` | Adaptive energy VAD |
| `crates/danphe-core/src/controller.rs` | Barge-in and backchannel policy |
| `crates/danphe-core/src/turn.rs` | Turn ids, clock, stages |
| `crates/danphe-core/src/cancel.rs` | Cooperative cancellation token |
| `crates/danphe-providers/src/stt.rs` | STT traits and adapters |
| `crates/danphe-providers/src/llm.rs` | LLM traits and adapters |
| `crates/danphe-providers/src/tts.rs` | TTS traits and adapters |
| `crates/danphe-providers/src/wav.rs` | WAV encode/decode |
| `crates/danphe-cli/src/audio_io.rs` | cpal streams, device listing, shared AEC |
| `crates/danphe-cli/src/playback.rs` | Output-rate playback queue and events |
| `crates/danphe-cli/src/config.rs` | TOML config, validation, provider construction |
| `crates/danphe-cli/src/conversation.rs` | Turn pipeline and worker |
| `crates/danphe-cli/src/runtime.rs` | Always-on capture and full-duplex runtime |
| `crates/danphe-cli/src/selftest.rs` | Hardware-free scenario checks |
| `crates/danphe-cli/src/main.rs` | CLI commands and startup wiring |
| `config/default.toml` | Mock-default configuration |
| `config/openai.toml` | Premium hosted OpenAI configuration (env-var key) |
