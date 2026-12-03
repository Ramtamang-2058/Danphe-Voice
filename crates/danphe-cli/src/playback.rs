//! Thread-safe playback queue shared by the agent and the audio callback.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use crossbeam_channel::{Receiver, Sender, unbounded};
use danphe_core::{AudioBuffer, LinearResampler, TurnId};

/// Events emitted by the playback callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlaybackEvent {
    Started(TurnId),
    Finished(TurnId),
}

/// Optional events produced while filling one output buffer.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PlaybackUpdate {
    pub started: Option<TurnId>,
    pub finished: Option<TurnId>,
}

struct PlaybackState {
    sample_rate: u32,
    volume: f32,
    queue: VecDeque<f32>,
    active_turn: Option<TurnId>,
    started: bool,
    end_pending: bool,
    resampler: Option<LinearResampler>,
    resampler_input_rate: u32,
}

/// Cloneable handle used by both the runtime and the cpal callback.
#[derive(Clone)]
pub struct PlaybackHandle {
    state: Arc<Mutex<PlaybackState>>,
    events: Sender<PlaybackEvent>,
}

impl PlaybackHandle {
    /// Create a queue at the output device's sample rate.
    pub fn new(sample_rate: u32, volume: f32) -> (Self, Receiver<PlaybackEvent>) {
        assert!(sample_rate > 0, "output sample rate must be non-zero");
        let (events, receiver) = unbounded();
        let state = PlaybackState {
            sample_rate,
            volume: volume.clamp(0.0, 2.0),
            queue: VecDeque::new(),
            active_turn: None,
            started: false,
            end_pending: false,
            resampler: None,
            resampler_input_rate: 0,
        };
        (
            Self {
                state: Arc::new(Mutex::new(state)),
                events,
            },
            receiver,
        )
    }

    /// Begin a new turn, discarding any audio that was still queued.
    pub fn begin_turn(&self, turn: TurnId) {
        let mut state = self.lock();
        state.queue.clear();
        state.active_turn = Some(turn);
        state.started = false;
        state.end_pending = false;
        state.resampler = None;
        state.resampler_input_rate = 0;
    }

    /// Enqueue audio for `turn`. Returns `false` for stale turns.
    pub fn enqueue(&self, turn: TurnId, audio: AudioBuffer, end_of_turn: bool) -> bool {
        if audio.sample_rate == 0 {
            return false;
        }

        let mut state = self.lock();
        if state.active_turn != Some(turn) {
            return false;
        }

        let device_rate = state.sample_rate;
        if audio.sample_rate == device_rate {
            state.queue.extend(audio.samples);
        } else {
            if state.resampler.is_none() || state.resampler_input_rate != audio.sample_rate {
                state.resampler = Some(LinearResampler::new(audio.sample_rate, device_rate));
                state.resampler_input_rate = audio.sample_rate;
            }
            if let Some(resampler) = state.resampler.as_mut() {
                let estimated = (audio.samples.len() as f64 * device_rate as f64
                    / audio.sample_rate as f64)
                    .ceil() as usize
                    + 1;
                let mut converted = Vec::with_capacity(estimated);
                resampler.process(&audio.samples, &mut converted);
                state.queue.extend(converted);
            }
        }

        if end_of_turn {
            state.end_pending = true;
        }
        true
    }

    /// Immediately stop playback. Returns the turn that was interrupted.
    pub fn interrupt(&self) -> Option<TurnId> {
        let mut state = self.lock();
        let turn = state.active_turn.take();
        state.queue.clear();
        state.started = false;
        state.end_pending = false;
        state.resampler = None;
        state.resampler_input_rate = 0;
        turn
    }

    pub fn is_active(&self) -> bool {
        self.lock().active_turn.is_some()
    }

    #[cfg(test)]
    pub fn queued_samples(&self) -> usize {
        self.lock().queue.len()
    }

    /// Fill an output buffer. Called from the real-time output callback.
    pub fn fill(&self, output: &mut [f32]) -> PlaybackUpdate {
        let mut update = PlaybackUpdate::default();
        if output.is_empty() {
            return update;
        }

        let mut state = match self.state.try_lock() {
            Ok(state) => state,
            Err(_) => {
                output.fill(0.0);
                return update;
            }
        };

        if !state.started
            && state.active_turn.is_some()
            && (state.end_pending || !state.queue.is_empty())
        {
            state.started = true;
            update.started = state.active_turn;
            if let Some(turn) = update.started {
                let _ = self.events.try_send(PlaybackEvent::Started(turn));
            }
        }

        let volume = state.volume;
        for sample in output.iter_mut() {
            *sample = state.queue.pop_front().unwrap_or(0.0) * volume;
        }

        if state.queue.is_empty() && state.end_pending && state.started {
            update.finished = state.active_turn.take();
            state.started = false;
            state.end_pending = false;
            state.resampler = None;
            state.resampler_input_rate = 0;
            if let Some(turn) = update.finished {
                let _ = self.events.try_send(PlaybackEvent::Finished(turn));
            }
        }

        update
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PlaybackState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use danphe_core::audio::resampler::sine_wave;

    fn tone(sample_rate: u32, duration_ms: u32) -> AudioBuffer {
        AudioBuffer::new(
            sample_rate,
            sine_wave(sample_rate, 220.0, duration_ms, 0.25),
        )
    }

    #[test]
    fn plays_turn_and_emits_events() {
        let (playback, events) = PlaybackHandle::new(48_000, 1.0);
        let turn = TurnId::new(1);
        playback.begin_turn(turn);
        assert!(playback.enqueue(turn, tone(48_000, 40), true));

        let mut output = vec![0.0; 960];
        let update = playback.fill(&mut output);
        assert_eq!(update.started, Some(turn));
        assert_eq!(events.recv().unwrap(), PlaybackEvent::Started(turn));
        assert!(output.iter().any(|sample| sample.abs() > 0.01));

        let mut output = vec![0.0; 960];
        let update = playback.fill(&mut output);
        assert_eq!(update.finished, Some(turn));
        assert_eq!(events.recv().unwrap(), PlaybackEvent::Finished(turn));
        assert!(!playback.is_active());
    }

    #[test]
    fn empty_turn_finishes_immediately() {
        let (playback, events) = PlaybackHandle::new(48_000, 1.0);
        let turn = TurnId::new(3);
        playback.begin_turn(turn);
        assert!(playback.enqueue(turn, AudioBuffer::new(48_000, Vec::new()), true));

        let mut output = vec![0.0; 480];
        let update = playback.fill(&mut output);
        assert_eq!(update.started, Some(turn));
        assert_eq!(update.finished, Some(turn));
        assert_eq!(events.recv().unwrap(), PlaybackEvent::Started(turn));
        assert_eq!(events.recv().unwrap(), PlaybackEvent::Finished(turn));
        assert!(!playback.is_active());
    }

    #[test]
    fn rejects_stale_turns() {
        let (playback, _events) = PlaybackHandle::new(48_000, 1.0);
        playback.begin_turn(TurnId::new(2));
        assert!(!playback.enqueue(TurnId::new(1), tone(48_000, 20), true));
    }

    #[test]
    fn interrupt_clears_queue() {
        let (playback, _events) = PlaybackHandle::new(48_000, 1.0);
        let turn = TurnId::new(4);
        playback.begin_turn(turn);
        playback.enqueue(turn, tone(48_000, 100), true);
        assert_eq!(playback.interrupt(), Some(turn));
        assert!(!playback.is_active());
        assert_eq!(playback.queued_samples(), 0);
    }

    #[test]
    fn resamples_tts_to_device_rate() {
        let (playback, _events) = PlaybackHandle::new(48_000, 1.0);
        let turn = TurnId::new(9);
        playback.begin_turn(turn);
        playback.enqueue(turn, tone(24_000, 100), true);

        let mut total = 0;
        let mut finished = false;
        for _ in 0..10 {
            let mut output = vec![0.0; 960];
            let update = playback.fill(&mut output);
            total += output.len();
            finished |= update.finished == Some(turn);
            if finished {
                break;
            }
        }
        assert!(finished);
        assert!((4_300..=4_900).contains(&total), "total={total}");
    }
}
