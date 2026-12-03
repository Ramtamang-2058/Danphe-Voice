//! Voice activity detection.
//!
//! The prototype uses an adaptive-energy VAD with onset/offset hysteresis and
//! an absolute floor. It is deterministic, has no model download, and is good
//! enough to exercise the full-duplex controller. [`VoiceActivityDetector`] is
//! the seam for Silero VAD or a WebRTC VAD in production.

use crate::audio::rms_dbfs;

/// VAD contract. Frames should be a fixed duration (20 ms by default).
pub trait VoiceActivityDetector: Send {
    fn process(&mut self, frame: &[f32]) -> VadEvent;
    fn reset(&mut self);
    fn is_speech(&self) -> bool;
}

/// Result of processing one frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VadEvent {
    /// Whether the detector is currently in the speech state.
    pub speech: bool,
    /// True only on the frame where speech starts.
    pub onset: bool,
    /// True only on the frame where speech ends.
    pub offset: bool,
    /// Frame level in dBFS.
    pub energy_db: f32,
    /// Current adaptive noise-floor estimate in dBFS.
    pub noise_floor_db: f32,
    /// Frame signal-to-noise ratio in dB.
    pub snr_db: f32,
}

impl Default for VadEvent {
    fn default() -> Self {
        Self {
            speech: false,
            onset: false,
            offset: false,
            energy_db: -100.0,
            noise_floor_db: -60.0,
            snr_db: 0.0,
        }
    }
}

/// Tuning for the adaptive-energy VAD.
#[derive(Debug, Clone, Copy)]
pub struct VadConfig {
    pub sample_rate: u32,
    pub frame_ms: u32,
    /// Frames must exceed the noise floor by this much to start speech.
    pub onset_snr_db: f32,
    /// Speech continues while frames exceed the noise floor by this much.
    pub release_snr_db: f32,
    /// Absolute level below which a frame can never start speech.
    pub absolute_floor_db: f32,
    /// Consecutive frames above the onset threshold required to start.
    pub onset_frames: u32,
    /// Silence duration required to end speech.
    pub hangover_ms: u32,
    /// Per-frame adaptation rate of the noise floor.
    pub noise_floor_adaptation: f32,
}

impl Default for VadConfig {
    fn default() -> Self {
        Self {
            sample_rate: 16_000,
            frame_ms: 20,
            onset_snr_db: 6.0,
            release_snr_db: 3.0,
            absolute_floor_db: -55.0,
            onset_frames: 2,
            hangover_ms: 300,
            noise_floor_adaptation: 0.05,
        }
    }
}

/// Adaptive-energy voice activity detector.
#[derive(Debug, Clone)]
pub struct EnergyVad {
    config: VadConfig,
    noise_floor_db: f32,
    speaking: bool,
    above_frames: u32,
    below_frames: u32,
    hangover_frames: u32,
}

impl EnergyVad {
    pub fn new(config: VadConfig) -> Self {
        assert!(config.sample_rate > 0, "sample rate must be non-zero");
        assert!(config.frame_ms > 0, "frame duration must be non-zero");
        let hangover_frames = config.hangover_ms.div_ceil(config.frame_ms);
        Self {
            config,
            noise_floor_db: -60.0,
            speaking: false,
            above_frames: 0,
            below_frames: 0,
            hangover_frames: hangover_frames.max(1),
        }
    }

    pub fn config(&self) -> VadConfig {
        self.config
    }

    pub fn noise_floor_db(&self) -> f32 {
        self.noise_floor_db
    }
}

impl VoiceActivityDetector for EnergyVad {
    fn process(&mut self, frame: &[f32]) -> VadEvent {
        let energy_db = rms_dbfs(frame);

        if !self.speaking {
            let quiet_enough = energy_db < self.noise_floor_db + self.config.onset_snr_db;
            if quiet_enough {
                let adaptation = self.config.noise_floor_adaptation;
                self.noise_floor_db += adaptation * (energy_db - self.noise_floor_db);
                self.noise_floor_db = self.noise_floor_db.clamp(-90.0, -20.0);
            }
        }

        let snr_db = energy_db - self.noise_floor_db;
        let start_threshold =
            (self.noise_floor_db + self.config.onset_snr_db).max(self.config.absolute_floor_db);
        let continue_threshold = (self.noise_floor_db + self.config.release_snr_db)
            .max(self.config.absolute_floor_db - 6.0);

        let mut onset = false;
        let mut offset = false;

        if self.speaking {
            if energy_db > continue_threshold {
                self.below_frames = 0;
            } else {
                self.below_frames += 1;
                if self.below_frames >= self.hangover_frames {
                    self.speaking = false;
                    self.below_frames = 0;
                    offset = true;
                }
            }
        } else if energy_db > start_threshold {
            self.above_frames += 1;
            if self.above_frames >= self.config.onset_frames {
                self.speaking = true;
                self.above_frames = 0;
                self.below_frames = 0;
                onset = true;
            }
        } else {
            self.above_frames = 0;
        }

        VadEvent {
            speech: self.speaking,
            onset,
            offset,
            energy_db,
            noise_floor_db: self.noise_floor_db,
            snr_db,
        }
    }

    fn reset(&mut self) {
        self.noise_floor_db = -60.0;
        self.speaking = false;
        self.above_frames = 0;
        self.below_frames = 0;
    }

    fn is_speech(&self) -> bool {
        self.speaking
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::resampler::sine_wave;

    fn frames(samples: &[f32], frame_size: usize) -> impl Iterator<Item = &[f32]> {
        samples.chunks(frame_size)
    }

    #[test]
    fn quiet_room_does_not_trigger() {
        let config = VadConfig::default();
        let mut vad = EnergyVad::new(config);
        let silence = vec![0.0_f32; config.sample_rate as usize];
        let mut any_speech = false;
        for frame in frames(&silence, 320) {
            let event = vad.process(frame);
            any_speech |= event.onset;
        }
        assert!(!any_speech);
        assert!(!vad.is_speech());
    }

    #[test]
    fn detects_onset_and_offset_with_hangover() {
        let config = VadConfig::default();
        let mut vad = EnergyVad::new(config);
        let tone = sine_wave(config.sample_rate, 440.0, 500, 0.5);
        let silence = vec![0.0_f32; config.sample_rate as usize / 2];

        let mut onset_at = None;
        for (index, frame) in frames(&tone, 320).enumerate() {
            let event = vad.process(frame);
            if event.onset {
                onset_at = Some(index);
            }
        }
        assert!(onset_at.is_some(), "expected an onset");
        assert!(vad.is_speech());

        let mut offset_at = None;
        for (index, frame) in frames(&silence, 320).enumerate() {
            let event = vad.process(frame);
            if event.offset {
                offset_at = Some(index);
                break;
            }
        }
        assert!(offset_at.is_some(), "expected an offset");
        assert!(!vad.is_speech());
    }

    #[test]
    fn adapts_to_a_steady_background_floor() {
        let config = VadConfig {
            absolute_floor_db: -45.0,
            ..VadConfig::default()
        };
        let mut vad = EnergyVad::new(config);
        let ambient = sine_wave(config.sample_rate, 120.0, 3_000, 0.002);
        for frame in frames(&ambient, 320) {
            vad.process(frame);
        }
        assert!(
            vad.noise_floor_db() > -70.0,
            "noise floor did not adapt: {}",
            vad.noise_floor_db()
        );

        let tone = sine_wave(config.sample_rate, 440.0, 200, 0.5);
        let mut onset = false;
        for frame in frames(&tone, 320) {
            onset |= vad.process(frame).onset;
        }
        assert!(onset, "expected speech after ambient adaptation");
    }

    #[test]
    fn reset_returns_to_idle() {
        let config = VadConfig::default();
        let mut vad = EnergyVad::new(config);
        let tone = sine_wave(config.sample_rate, 440.0, 200, 0.5);
        for frame in frames(&tone, 320) {
            vad.process(frame);
        }
        assert!(vad.is_speech());
        vad.reset();
        assert!(!vad.is_speech());
        assert_eq!(vad.noise_floor_db(), -60.0);
    }
}
