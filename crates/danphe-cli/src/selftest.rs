//! Hardware-free end-to-end checks run by `danphe selftest`.

use danphe_core::audio::resampler::sine_wave;
use danphe_core::{
    AudioBuffer, BargeInDecision, CancelToken, EnergyVad, FullDuplexConfig, FullDuplexController,
    InterruptReason, TurnId, VadConfig, VadEvent, VoiceActivityDetector,
};
use danphe_providers::{MockLlm, MockStt, MockTts};

use crate::conversation::{ConversationConfig, Pipeline, execute_turn};
use crate::playback::PlaybackHandle;

pub fn run() -> Result<(), String> {
    println!("Danphe Voice full-duplex selftest");
    check_pipeline()?;
    check_backchannel()?;
    check_barge_in()?;
    check_simultaneous_start()?;
    check_stale_turn_and_flush()?;
    println!("selftest passed");
    Ok(())
}

fn check_pipeline() -> Result<(), String> {
    let stt = MockStt::scripted(["I would like an appointment."]);
    let llm = MockLlm::scripted(["Sure, what day works for you?"]);
    let tts = MockTts::new();
    let config = ConversationConfig {
        system_prompt: "You are a front desk.".to_string(),
        temperature: 0.0,
        max_tokens: 32,
        max_history_messages: 10,
    };
    let audio = AudioBuffer::new(16_000, vec![0.0; 3_200]);
    let result = execute_turn(
        Pipeline {
            stt: &stt,
            llm: &llm,
            tts: &tts,
        },
        &audio,
        &[],
        &config,
        &CancelToken::new(),
        &mut (),
    )
    .map_err(|error| format!("pipeline failed: {error}"))?;

    if result.transcript != "I would like an appointment." {
        return Err(format!("unexpected transcript: {}", result.transcript));
    }
    if result.reply != "Sure, what day works for you?" {
        return Err(format!("unexpected reply: {}", result.reply));
    }
    if result.audio.is_empty() {
        return Err("TTS returned empty audio".to_string());
    }
    println!(
        "[1/5] STT -> LLM -> TTS ........ ok ({} ms of speech)",
        result.audio.duration_ms().round()
    );
    Ok(())
}

fn check_backchannel() -> Result<(), String> {
    let mut sim = Sim::new();
    sim.speaking_agent(TurnId::new(1));
    let decisions = sim.user_speech(200);
    let offset = sim.user_silence(100);
    let backchannel = decisions
        .iter()
        .chain(offset.iter())
        .any(|decision| matches!(decision, BargeInDecision::Backchannel { .. }));
    if !backchannel {
        return Err("short 'mhm' was not classified as a backchannel".to_string());
    }
    if !sim.controller.is_agent_active() {
        return Err("backchannel incorrectly interrupted the agent".to_string());
    }
    println!("[2/5] short backchannel ........ ok (agent kept speaking)");
    Ok(())
}

fn check_barge_in() -> Result<(), String> {
    let mut sim = Sim::new();
    sim.speaking_agent(TurnId::new(2));
    let decisions = sim.user_speech(800);
    let Some(BargeInDecision::Interrupt { turn, reason }) = decisions
        .iter()
        .find(|decision| decision.is_interrupt())
        .copied()
    else {
        return Err("sustained speech did not interrupt the agent".to_string());
    };
    if turn != TurnId::new(2) {
        return Err(format!("interrupt reported wrong turn: {turn}"));
    }
    if reason != InterruptReason::SustainedSpeech {
        return Err(format!("unexpected interrupt reason: {reason:?}"));
    }
    if sim.controller.is_agent_active() {
        return Err("agent is still active after barge-in".to_string());
    }
    println!("[3/5] sustained barge-in ....... ok (agent yielded)");
    Ok(())
}

fn check_simultaneous_start() -> Result<(), String> {
    let mut sim = Sim::new();
    sim.advance(1_000);
    let turn = TurnId::new(3);
    sim.controller.on_thinking_started(turn, sim.now_ms());
    let decisions = sim.user_speech(40);
    let simultaneous = decisions.iter().any(|decision| {
        matches!(
            decision,
            BargeInDecision::Interrupt {
                reason: InterruptReason::SimultaneousStart,
                ..
            }
        )
    });
    if !simultaneous {
        return Err("near-simultaneous start did not yield to the user".to_string());
    }
    println!("[4/5] simultaneous start ....... ok (agent yielded)");
    Ok(())
}

fn check_stale_turn_and_flush() -> Result<(), String> {
    let mut sim = Sim::new();
    sim.advance(1_000);
    let current = TurnId::new(5);
    sim.controller.on_thinking_started(current, sim.now_ms());
    sim.controller.on_turn_finished(TurnId::new(4));
    if sim.controller.activity().turn() != Some(current) {
        return Err("stale turn completion cleared the current turn".to_string());
    }

    let (playback, _events) = PlaybackHandle::new(24_000, 1.0);
    let turn = TurnId::new(9);
    playback.begin_turn(turn);
    let audio = AudioBuffer::new(24_000, sine_wave(24_000, 220.0, 100, 0.2));
    if !playback.enqueue(turn, audio, true) {
        return Err("playback rejected the queued turn".to_string());
    }
    if playback.interrupt() != Some(turn) {
        return Err("playback flush did not report the interrupted turn".to_string());
    }
    if playback.is_active() {
        return Err("playback is still active after flush".to_string());
    }
    println!("[5/5] stale turn + flush ....... ok (ignored and cleared)");
    Ok(())
}

struct Sim {
    controller: FullDuplexController,
    vad: EnergyVad,
    now_ms: u64,
    sample_rate: u32,
    frame_ms: u32,
}

impl Sim {
    fn new() -> Self {
        let sample_rate = 16_000;
        let frame_ms = 20;
        Self {
            controller: FullDuplexController::new(FullDuplexConfig {
                enabled: true,
                barge_in_ms: 500,
                backchannel_max_ms: 250,
                barge_in_words: 3,
                double_start_window_ms: 350,
                barge_in_during_thinking: true,
            }),
            vad: EnergyVad::new(VadConfig {
                sample_rate,
                frame_ms,
                absolute_floor_db: -40.0,
                onset_frames: 2,
                hangover_ms: 0,
                ..VadConfig::default()
            }),
            now_ms: 0,
            sample_rate,
            frame_ms,
        }
    }

    fn speaking_agent(&mut self, turn: TurnId) {
        self.advance(1_000);
        self.controller.on_playback_started(turn, self.now_ms());
        self.advance(400);
    }

    fn advance(&mut self, duration_ms: u64) {
        self.now_ms += duration_ms;
    }

    fn now_ms(&self) -> u64 {
        self.now_ms
    }

    fn user_speech(&mut self, duration_ms: u32) -> Vec<BargeInDecision> {
        let frame = sine_wave(self.sample_rate, 220.0, self.frame_ms, 0.5);
        self.feed(&frame, duration_ms)
    }

    fn user_silence(&mut self, duration_ms: u32) -> Vec<BargeInDecision> {
        let frame = vec![0.0; self.frame_samples()];
        self.feed(&frame, duration_ms)
    }

    fn feed(&mut self, frame: &[f32], duration_ms: u32) -> Vec<BargeInDecision> {
        let mut decisions = Vec::new();
        let frames = (duration_ms / self.frame_ms).max(1);
        for _ in 0..frames {
            let event = self.vad.process(frame);
            self.step(&event, &mut decisions);
        }
        decisions
    }

    fn step(&mut self, event: &VadEvent, decisions: &mut Vec<BargeInDecision>) {
        let decision = self.controller.on_vad(event, self.now_ms);
        if decision != BargeInDecision::None {
            decisions.push(decision);
        }
        self.now_ms += self.frame_ms as u64;
    }

    fn frame_samples(&self) -> usize {
        (self.sample_rate as u64 * self.frame_ms as u64 / 1000) as usize
    }
}
