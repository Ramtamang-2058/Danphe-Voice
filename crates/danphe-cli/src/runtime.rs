//! Always-on capture loop, VAD segmentation, playbook, and barge-in wiring.

use std::collections::VecDeque;
use std::time::Instant;

use crossbeam_channel::{Receiver, Sender, select};
use danphe_core::audio::{AudioFormat, linear_to_db};
use danphe_core::{
    AudioBuffer, BargeInDecision, CancelToken, Denoiser, EnergyVad,
    FullDuplexConfig as ControllerConfig, FullDuplexController, InterruptReason, NoiseGate,
    NoiseGateConfig, TurnClock, TurnId, VadConfig, VadEvent, VoiceActivityDetector,
};
use danphe_providers::ChatMessage;

use crate::config::RunConfig;
use crate::conversation::{ConversationEngine, TurnEvent};
use crate::playback::{PlaybackEvent, PlaybackHandle};

struct ActiveTurn {
    turn: TurnId,
    cancel: CancelToken,
}

const PLAYBACK_TAIL_GUARD_MS: u64 = 300;

struct Capture {
    samples: Vec<f32>,
    speech_ms: u32,
    silence_ms: u32,
}

pub struct Runtime {
    engine: ConversationEngine,
    playback: PlaybackHandle,
    turn_tx: Sender<TurnEvent>,
    controller: FullDuplexController,
    vad: EnergyVad,
    denoise: Option<NoiseGate>,
    clock: TurnClock,
    history: Vec<ChatMessage>,
    active: Option<ActiveTurn>,
    capture: Option<Capture>,
    pending: Vec<f32>,
    pre_roll: VecDeque<f32>,
    pre_roll_samples: usize,
    frame_samples: usize,
    frame_ms: u32,
    pipeline_rate: u32,
    min_speech_ms: u32,
    max_utterance_ms: u32,
    vad_silence_ms: u32,
    barge_in_enabled: bool,
    playback_guard_until_ms: u64,
    max_history_messages: usize,
    started: Instant,
}

impl Runtime {
    pub fn new(
        config: &RunConfig,
        engine: ConversationEngine,
        playback: PlaybackHandle,
        turn_tx: Sender<TurnEvent>,
    ) -> Self {
        let audio = &config.audio;
        let full_duplex = &config.full_duplex;
        let pipeline_rate = audio.sample_rate;
        let format = AudioFormat::new(pipeline_rate);
        let frame_samples = format.samples_for_ms(audio.frame_ms).max(1);
        let pre_roll_samples = format.samples_for_ms(audio.pre_roll_ms);

        let vad = EnergyVad::new(VadConfig {
            sample_rate: pipeline_rate,
            frame_ms: audio.frame_ms,
            absolute_floor_db: linear_to_db(full_duplex.voice_threshold).clamp(-90.0, -20.0),
            // End-of-utterance silence is tracked by the segmentation logic.
            // Keep VAD hangover tiny so barge-in sees the real speech duration.
            hangover_ms: 0,
            ..VadConfig::default()
        });
        let denoise = full_duplex.denoise_enabled.then(|| {
            NoiseGate::new(NoiseGateConfig {
                sample_rate: pipeline_rate,
                threshold_db: full_duplex.noise_gate_snr_db,
                ..NoiseGateConfig::default()
            })
        });
        let controller = FullDuplexController::new(ControllerConfig {
            enabled: full_duplex.barge_in_enabled,
            barge_in_ms: full_duplex.barge_in_ms,
            backchannel_max_ms: full_duplex.backchannel_max_ms,
            barge_in_words: full_duplex.barge_in_words as usize,
            double_start_window_ms: full_duplex.double_start_window_ms,
            barge_in_during_thinking: full_duplex.barge_in_during_thinking,
        });

        tracing::info!(
            pipeline_rate,
            frame_ms = audio.frame_ms,
            pre_roll_ms = audio.pre_roll_ms,
            "runtime ready"
        );

        Self {
            engine,
            playback,
            turn_tx,
            controller,
            vad,
            denoise,
            clock: TurnClock::new(),
            history: Vec::new(),
            active: None,
            capture: None,
            pending: Vec::with_capacity(frame_samples * 4),
            pre_roll: VecDeque::with_capacity(pre_roll_samples.max(1)),
            pre_roll_samples,
            frame_samples,
            frame_ms: audio.frame_ms,
            pipeline_rate,
            min_speech_ms: full_duplex.min_utterance_ms,
            max_utterance_ms: audio.max_utterance_ms,
            vad_silence_ms: full_duplex.vad_silence_ms.max(audio.frame_ms),
            barge_in_enabled: full_duplex.barge_in_enabled,
            playback_guard_until_ms: 0,
            max_history_messages: config.agent.max_history_messages,
            started: Instant::now(),
        }
    }

    pub fn run(
        mut self,
        mic_rx: Receiver<Vec<f32>>,
        turn_rx: Receiver<TurnEvent>,
        playback_rx: Receiver<PlaybackEvent>,
        shutdown: Receiver<()>,
    ) {
        loop {
            select! {
                recv(mic_rx) -> message => match message {
                    Ok(chunk) => self.on_mic(chunk),
                    Err(_) => {
                        tracing::info!("microphone stream closed");
                        break;
                    }
                },
                recv(turn_rx) -> message => {
                    if let Ok(event) = message {
                        self.on_turn_event(event);
                    }
                },
                recv(playback_rx) -> message => {
                    if let Ok(event) = message {
                        self.on_playback_event(event);
                    }
                },
                recv(shutdown) -> _ => {
                    tracing::info!("shutdown requested");
                    break;
                }
            }
        }
        self.shutdown();
    }

    fn on_mic(&mut self, chunk: Vec<f32>) {
        self.pending.extend(chunk);
        while self.pending.len() >= self.frame_samples {
            let frame: Vec<f32> = self.pending.drain(..self.frame_samples).collect();
            self.process_frame(frame);
        }
    }

    fn process_frame(&mut self, mut frame: Vec<f32>) {
        let now_ms = self.now_ms();
        if !self.barge_in_enabled
            && (self.controller.is_agent_active() || now_ms < self.playback_guard_until_ms)
        {
            return;
        }

        if let Some(denoise) = self.denoise.as_mut() {
            denoise.process(&mut frame);
        }

        self.pre_roll.extend(frame.iter().copied());
        while self.pre_roll.len() > self.pre_roll_samples {
            self.pre_roll.pop_front();
        }

        let event = self.vad.process(&frame);
        let decision = self.controller.on_vad(&event, now_ms);

        match decision {
            BargeInDecision::Interrupt { turn, reason } => {
                self.interrupt(turn, reason);
            }
            BargeInDecision::Backchannel { turn, duration_ms } => {
                tracing::debug!(%turn, duration_ms, "ignoring backchannel");
                self.capture = None;
            }
            BargeInDecision::None => {}
        }

        self.update_capture(&frame, &event, now_ms);
    }

    fn update_capture(&mut self, frame: &[f32], event: &VadEvent, now_ms: u64) {
        if event.onset {
            let samples: Vec<f32> = self.pre_roll.iter().copied().collect();
            self.capture = Some(Capture {
                samples,
                speech_ms: self.frame_ms,
                silence_ms: 0,
            });
            tracing::debug!(
                energy_db = event.energy_db,
                snr_db = event.snr_db,
                "speech onset"
            );
            return;
        }

        let mut hit_max = false;
        let mut end_of_utterance = false;
        if let Some(capture) = self.capture.as_mut() {
            capture.samples.extend_from_slice(frame);
            if event.speech {
                capture.speech_ms = capture.speech_ms.saturating_add(self.frame_ms);
                capture.silence_ms = 0;
            } else {
                capture.silence_ms = capture.silence_ms.saturating_add(self.frame_ms);
            }
            let duration_ms =
                capture.samples.len() as u64 * 1000 / self.pipeline_rate.max(1) as u64;
            hit_max = duration_ms >= self.max_utterance_ms as u64;
            end_of_utterance = capture.silence_ms >= self.vad_silence_ms;
        }

        if hit_max {
            tracing::warn!(
                max_utterance_ms = self.max_utterance_ms,
                "maximum utterance length reached"
            );
            self.finalize_capture(now_ms);
            return;
        }

        if end_of_utterance {
            self.finalize_capture(now_ms);
        }
    }

    fn finalize_capture(&mut self, now_ms: u64) {
        let Some(capture) = self.capture.take() else {
            return;
        };

        if capture.speech_ms < self.min_speech_ms {
            tracing::debug!(speech_ms = capture.speech_ms, "discarding short utterance");
            return;
        }

        if self.controller.is_agent_active() {
            tracing::info!(
                speech_ms = capture.speech_ms,
                "discarding overlap below the barge-in threshold"
            );
            return;
        }

        if let Some(active) = self.active.take() {
            active.cancel.cancel();
            self.playback.interrupt();
            self.controller.on_listening();
        }

        let turn = self.clock.issue();
        let cancel = CancelToken::new();
        self.active = Some(ActiveTurn {
            turn,
            cancel: cancel.clone(),
        });
        self.controller.on_thinking_started(turn, now_ms);

        let audio = AudioBuffer::new(self.pipeline_rate, capture.samples);
        tracing::info!(
            %turn,
            speech_ms = capture.speech_ms,
            duration_ms = audio.duration_ms(),
            "starting turn"
        );
        self.engine.start_turn(
            turn,
            audio,
            self.history.clone(),
            cancel,
            self.turn_tx.clone(),
        );
    }

    fn interrupt(&mut self, turn: TurnId, reason: InterruptReason) {
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.turn == turn)
        {
            if let Some(active) = self.active.take() {
                active.cancel.cancel();
            }
        }
        let flushed = self.playback.interrupt();
        self.controller.on_listening();
        tracing::info!(%turn, ?reason, flushed = flushed.is_some(), "barge-in accepted");
    }

    fn on_turn_event(&mut self, event: TurnEvent) {
        let turn = event.turn();
        let current = self.active.as_ref().map(|active| active.turn);
        if current != Some(turn) {
            tracing::debug!(%turn, "ignoring stale turn event");
            return;
        }

        match event {
            TurnEvent::Stage { turn, stage } => {
                tracing::debug!(%turn, ?stage, "turn stage");
            }
            TurnEvent::Transcript { turn, text } => {
                tracing::info!(%turn, transcript = %text, "user");
            }
            TurnEvent::Reply { turn, text } => {
                tracing::info!(%turn, reply = %text, "agent");
            }
            TurnEvent::Audio {
                turn,
                transcript,
                reply,
                audio,
            } => {
                self.history.push(ChatMessage::user(transcript));
                self.history.push(ChatMessage::assistant(reply));
                self.trim_history();

                self.playback.begin_turn(turn);
                if self.playback.enqueue(turn, audio, true) {
                    tracing::info!(%turn, "reply queued for playback");
                } else {
                    tracing::warn!(%turn, "playback rejected reply");
                    self.finish_turn(turn);
                }
            }
            TurnEvent::NoSpeech { turn } => {
                tracing::info!(%turn, "no speech recognized");
                self.finish_turn(turn);
            }
            TurnEvent::Cancelled { turn } => {
                tracing::debug!(%turn, "turn worker cancelled");
                self.finish_turn(turn);
            }
            TurnEvent::Failed { turn, error } => {
                tracing::error!(%turn, %error, "turn failed");
                self.finish_turn(turn);
            }
        }
    }

    fn on_playback_event(&mut self, event: PlaybackEvent) {
        match event {
            PlaybackEvent::Started(turn) => {
                if !self.barge_in_enabled {
                    self.capture = None;
                }
                if self
                    .active
                    .as_ref()
                    .is_some_and(|active| active.turn == turn)
                {
                    self.controller.on_playback_started(turn, self.now_ms());
                    tracing::info!(%turn, "playback started");
                }
            }
            PlaybackEvent::Finished(turn) => {
                if self
                    .active
                    .as_ref()
                    .is_some_and(|active| active.turn == turn)
                {
                    self.active = None;
                    self.controller.on_turn_finished(turn);
                    if !self.barge_in_enabled {
                        self.capture = None;
                        self.playback_guard_until_ms = self.now_ms() + PLAYBACK_TAIL_GUARD_MS;
                    }
                    tracing::info!(%turn, "turn complete");
                }
            }
        }
    }

    fn finish_turn(&mut self, turn: TurnId) {
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.turn == turn)
        {
            self.active = None;
        }
        self.playback.interrupt();
        self.controller.on_turn_finished(turn);
    }

    fn trim_history(&mut self) {
        let max = self.max_history_messages;
        if self.history.len() > max {
            let excess = self.history.len() - max;
            self.history.drain(0..excess);
        }
    }

    fn shutdown(&mut self) {
        if let Some(active) = self.active.take() {
            active.cancel.cancel();
        }
        self.playback.interrupt();
        self.controller.on_listening();
        tracing::info!("runtime stopped");
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }
}
