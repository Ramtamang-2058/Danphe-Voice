//! Lightweight noise suppression for the capture path.
//!
//! The baseline is a one-pole high-pass filter followed by an adaptive noise
//! gate with smoothed attack/release. It is real-time safe and dependency-free.
//! [`Denoiser`] is the seam for RNNoise, DeepFilterNet, or a WebRTC noise
//! suppressor when better quality is required.

use std::f32::consts::PI;

use crate::audio::{db_to_linear, linear_to_db, rms_dbfs};

/// Noise suppression contract. Input and output are mono `f32` samples.
pub trait Denoiser: Send {
    fn process(&mut self, samples: &mut [f32]);
    fn reset(&mut self);
}

/// Tuning for the adaptive gate.
#[derive(Debug, Clone, Copy)]
pub struct NoiseGateConfig {
    pub sample_rate: u32,
    /// High-pass corner frequency. Removes rumble and DC offset.
    pub highpass_hz: f32,
    /// Gate opens when frame SNR is above this many dB over the noise floor.
    pub threshold_db: f32,
    /// Soft-knee width above and below the threshold.
    pub knee_db: f32,
    /// Gain smoothing when the gate opens.
    pub attack_ms: f32,
    /// Gain smoothing when the gate closes.
    pub release_ms: f32,
    /// How quickly the noise floor follows quiet frames, per frame.
    pub noise_floor_adaptation: f32,
}

impl Default for NoiseGateConfig {
    fn default() -> Self {
        Self {
            sample_rate: 16_000,
            highpass_hz: 80.0,
            threshold_db: 6.0,
            knee_db: 6.0,
            attack_ms: 5.0,
            release_ms: 120.0,
            noise_floor_adaptation: 0.08,
        }
    }
}

/// Adaptive noise gate with a first-order high-pass stage.
#[derive(Debug, Clone)]
pub struct NoiseGate {
    config: NoiseGateConfig,
    highpass_alpha: f32,
    previous_input: f32,
    previous_output: f32,
    noise_floor_db: f32,
    gain: f32,
    initialized: bool,
}

impl NoiseGate {
    pub fn new(config: NoiseGateConfig) -> Self {
        assert!(config.sample_rate > 0, "sample rate must be non-zero");
        assert!(config.threshold_db >= 0.0, "threshold must be non-negative");
        let highpass_alpha = (-2.0 * PI * config.highpass_hz / config.sample_rate as f32).exp();
        Self {
            config,
            highpass_alpha,
            previous_input: 0.0,
            previous_output: 0.0,
            noise_floor_db: -60.0,
            gain: 0.0,
            initialized: false,
        }
    }

    pub fn config(&self) -> NoiseGateConfig {
        self.config
    }

    pub fn gain(&self) -> f32 {
        self.gain
    }

    pub fn noise_floor_db(&self) -> f32 {
        self.noise_floor_db
    }

    fn highpass(&mut self, samples: &mut [f32]) {
        let alpha = self.highpass_alpha;
        for sample in samples.iter_mut() {
            let input = *sample;
            let output = alpha * (self.previous_output + input - self.previous_input);
            self.previous_input = input;
            self.previous_output = output;
            *sample = output;
        }
    }
}

impl Denoiser for NoiseGate {
    fn process(&mut self, samples: &mut [f32]) {
        if samples.is_empty() {
            return;
        }

        self.highpass(samples);
        let level_db = rms_dbfs(samples);

        if !self.initialized {
            self.noise_floor_db = level_db.clamp(-90.0, -20.0);
            self.gain = if level_db > self.noise_floor_db + self.config.threshold_db {
                1.0
            } else {
                0.0
            };
            self.initialized = true;
        } else if level_db < self.noise_floor_db + self.config.threshold_db {
            let adaptation = self.config.noise_floor_adaptation;
            self.noise_floor_db += adaptation * (level_db - self.noise_floor_db);
            self.noise_floor_db = self.noise_floor_db.clamp(-90.0, -20.0);
        }

        let snr_db = level_db - self.noise_floor_db;
        let target =
            ((snr_db - self.config.threshold_db) / self.config.knee_db + 0.5).clamp(0.0, 1.0);

        let frame_ms = samples.len() as f32 * 1000.0 / self.config.sample_rate as f32;
        let time_constant_ms = if target > self.gain {
            self.config.attack_ms
        } else {
            self.config.release_ms
        };
        let smoothing = 1.0 - (-frame_ms / time_constant_ms.max(0.1)).exp();
        self.gain += (target - self.gain) * smoothing;

        let gain = self.gain;
        for sample in samples.iter_mut() {
            *sample *= gain;
        }
    }

    fn reset(&mut self) {
        self.previous_input = 0.0;
        self.previous_output = 0.0;
        self.noise_floor_db = -60.0;
        self.gain = 0.0;
        self.initialized = false;
    }
}

/// Convert a frame level to a linear gate gain without smoothing.
///
/// Useful for meters and tests; the live gate uses smoothed gain internally.
pub fn instantaneous_gain(
    level_db: f32,
    noise_floor_db: f32,
    threshold_db: f32,
    knee_db: f32,
) -> f32 {
    let snr_db = level_db - noise_floor_db;
    ((snr_db - threshold_db) / knee_db.max(0.1) + 0.5).clamp(0.0, 1.0)
}

/// Convenience conversion used by UI meters.
pub fn db_attenuation(gain: f32) -> f32 {
    linear_to_db(gain.max(f32::EPSILON))
}

/// Convenience conversion used by tests and meters.
pub fn amplitude_for_db(db: f32) -> f32 {
    db_to_linear(db)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::resampler::sine_wave;
    use crate::audio::rms;

    fn process_frames(gate: &mut NoiseGate, samples: &[f32], frame_size: usize) -> Vec<f32> {
        let mut output = samples.to_vec();
        for frame in output.chunks_mut(frame_size) {
            gate.process(frame);
        }
        output
    }

    #[test]
    fn silence_stays_quiet() {
        let mut gate = NoiseGate::new(NoiseGateConfig::default());
        let input = vec![0.0_f32; 16_000];
        let output = process_frames(&mut gate, &input, 320);
        assert!(rms(&output) < 1e-5, "rms={}", rms(&output));
    }

    #[test]
    fn steady_tone_passes_after_attack() {
        let mut gate = NoiseGate::new(NoiseGateConfig::default());
        let input = sine_wave(16_000, 440.0, 300, 0.5);
        let output = process_frames(&mut gate, &input, 320);
        let tail = &output[output.len() / 2..];
        assert!(rms(tail) > 0.2, "tail rms={}", rms(tail));
    }

    #[test]
    fn highpass_removes_dc() {
        let mut gate = NoiseGate::new(NoiseGateConfig::default());
        let input = vec![0.5_f32; 8_000];
        let output = process_frames(&mut gate, &input, 320);
        let tail = &output[output.len() - 1_600..];
        assert!(rms(tail) < 0.05, "tail rms={}", rms(tail));
    }

    #[test]
    fn instant_gain_has_soft_knee() {
        assert_eq!(instantaneous_gain(-40.0, -60.0, 6.0, 6.0), 1.0);
        assert_eq!(instantaneous_gain(-100.0, -60.0, 6.0, 6.0), 0.0);
        let mid = instantaneous_gain(-54.0, -60.0, 6.0, 6.0);
        assert!((0.45..=0.55).contains(&mid), "mid={mid}");
    }
}
