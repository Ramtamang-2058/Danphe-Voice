//! Acoustic echo cancellation.
//!
//! The default implementation is a normalised least-mean-squares (NLMS)
//! adaptive filter with a fixed reference delay and a simple double-talk
//! guard. It is intentionally dependency-free so the prototype runs anywhere.
//! Production deployments should swap in WebRTC AEC3 or SpeexDSP behind the
//! same [`EchoCanceller`] trait.

use std::collections::VecDeque;

/// Adaptive echo canceller contract.
///
/// `push_reference` and `process` are expected to receive samples at the same
/// rate. The caller is responsible for serialising access if the playback and
/// capture callbacks run on different threads.
pub trait EchoCanceller: Send {
    /// Feed the far-end signal (what the agent is playing) into the canceller.
    fn push_reference(&mut self, reference: &[f32]);

    /// Estimate and subtract the echo from the near-end microphone samples.
    fn process(&mut self, near_end: &mut [f32]);

    /// Clear adaptive state while keeping configuration.
    fn reset(&mut self);
}

/// Tuning for the NLMS baseline.
#[derive(Debug, Clone, Copy)]
pub struct NlmsConfig {
    /// Number of adaptive taps. At 16 kHz, 512 taps covers 32 ms of echo tail.
    pub filter_len: usize,
    /// Normalised step size, typically `0.05..=0.5`.
    pub mu: f32,
    /// Fixed delay between the reference and microphone paths, in samples.
    pub delay_samples: usize,
    /// Freeze adaptation when near-end power exceeds this multiple of echo power.
    pub double_talk_ratio: f32,
    /// Normalisation floor to avoid division by zero.
    pub epsilon: f32,
}

impl Default for NlmsConfig {
    fn default() -> Self {
        Self {
            filter_len: 512,
            mu: 0.2,
            delay_samples: 0,
            double_talk_ratio: 9.0,
            epsilon: 1e-8,
        }
    }
}

impl NlmsConfig {
    pub fn with_delay_ms(mut self, delay_ms: u32, sample_rate: u32) -> Self {
        self.delay_samples = (sample_rate as u64 * delay_ms as u64 / 1000) as usize;
        self
    }
}

/// NLMS echo canceller with a circular reference history.
#[derive(Debug, Clone)]
pub struct NlmsEchoCanceller {
    config: NlmsConfig,
    weights: Vec<f32>,
    history: Vec<f32>,
    history_cursor: usize,
    reference_delay: VecDeque<f32>,
}

impl NlmsEchoCanceller {
    pub fn new(config: NlmsConfig) -> Self {
        assert!(config.filter_len > 0, "filter length must be non-zero");
        assert!(config.mu > 0.0, "step size must be positive");
        Self {
            weights: vec![0.0; config.filter_len],
            history: vec![0.0; config.filter_len],
            history_cursor: 0,
            reference_delay: VecDeque::with_capacity(config.delay_samples + config.filter_len),
            config,
        }
    }

    pub fn config(&self) -> NlmsConfig {
        self.config
    }

    /// Current adaptive taps. Mostly useful for diagnostics and tests.
    pub fn weights(&self) -> &[f32] {
        &self.weights
    }
}

impl EchoCanceller for NlmsEchoCanceller {
    fn push_reference(&mut self, reference: &[f32]) {
        self.reference_delay.extend(reference.iter().copied());

        // Guard against unbounded growth if capture stalls while playback runs.
        let limit = self.config.delay_samples + self.config.filter_len + 16_384;
        while self.reference_delay.len() > limit {
            self.reference_delay.pop_front();
        }
    }

    fn process(&mut self, near_end: &mut [f32]) {
        let filter_len = self.config.filter_len;

        for sample in near_end.iter_mut() {
            let reference = self.reference_delay.pop_front().unwrap_or(0.0);
            self.history[self.history_cursor] = reference;

            let mut echo = 0.0_f32;
            let mut norm = 0.0_f32;
            for tap in 0..filter_len {
                let index = (self.history_cursor + tap) % filter_len;
                let value = self.history[index];
                echo += self.weights[tap] * value;
                norm += value * value;
            }

            let residual = *sample - echo;
            let near_power = residual * residual;
            let echo_power = echo * echo;
            let double_talk = echo_power > self.config.epsilon
                && near_power > self.config.double_talk_ratio * echo_power;

            if !double_talk && norm > self.config.epsilon {
                let step = self.config.mu * residual / (norm + self.config.epsilon);
                for tap in 0..filter_len {
                    let index = (self.history_cursor + tap) % filter_len;
                    self.weights[tap] += step * self.history[index];
                }
            }

            *sample = residual;
            self.history_cursor = (self.history_cursor + 1) % filter_len;
        }
    }

    fn reset(&mut self) {
        self.weights.fill(0.0);
        self.history.fill(0.0);
        self.history_cursor = 0;
        self.reference_delay.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::rms;

    fn deterministic_noise(len: usize, seed: u64) -> Vec<f32> {
        let mut state = seed;
        (0..len)
            .map(|_| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1);
                let unit = ((state >> 33) as f32) / (u32::MAX as f32 / 2.0) - 1.0;
                unit * 0.5
            })
            .collect()
    }

    fn synthetic_mic(far_end: &[f32], delay: usize) -> Vec<f32> {
        let mut mic = vec![0.0; far_end.len()];
        for (index, sample) in mic.iter_mut().enumerate() {
            if index >= delay {
                *sample = 0.4 * far_end[index - delay];
            }
            if index > delay {
                *sample += 0.15 * far_end[index - delay - 1];
            }
        }
        mic
    }

    fn erle_db(before: f32, after: f32) -> f32 {
        if after <= f32::EPSILON {
            f32::INFINITY
        } else {
            10.0 * (before / after).log10()
        }
    }

    #[test]
    fn cancels_a_synthetic_echo_path() {
        let sample_rate = 16_000;
        let far_end = deterministic_noise(sample_rate as usize * 2, 0x5eed);
        let mic = synthetic_mic(&far_end, 16);

        let mut canceller = NlmsEchoCanceller::new(NlmsConfig {
            filter_len: 512,
            mu: 0.25,
            ..NlmsConfig::default()
        });

        let chunk = 160;
        let mut residual = Vec::with_capacity(mic.len());
        for (far_chunk, mic_chunk) in far_end.chunks(chunk).zip(mic.chunks(chunk)) {
            canceller.push_reference(far_chunk);
            let mut near = mic_chunk.to_vec();
            canceller.process(&mut near);
            residual.extend_from_slice(&near);
        }

        let window = sample_rate as usize / 2;
        let before = rms(&mic[..window]);
        let after = rms(&residual[residual.len() - window..]);
        assert!(
            erle_db(before, after) > 10.0,
            "expected >10 dB ERLE, before={before:.5} after={after:.5}"
        );
    }

    #[test]
    fn is_passthrough_without_reference() {
        let input = deterministic_noise(320, 7);
        let mut canceller = NlmsEchoCanceller::new(NlmsConfig::default());
        let mut processed = input.clone();
        canceller.process(&mut processed);
        assert_eq!(processed, input);
    }

    #[test]
    fn reset_clears_learning() {
        let far_end = deterministic_noise(4_000, 11);
        let mic = synthetic_mic(&far_end, 8);
        let mut canceller = NlmsEchoCanceller::new(NlmsConfig {
            filter_len: 128,
            mu: 0.3,
            ..NlmsConfig::default()
        });

        for (far_chunk, mic_chunk) in far_end.chunks(160).zip(mic.chunks(160)) {
            canceller.push_reference(far_chunk);
            let mut near = mic_chunk.to_vec();
            canceller.process(&mut near);
        }
        assert!(canceller.weights().iter().any(|weight| weight.abs() > 0.01));

        canceller.reset();
        assert!(canceller.weights().iter().all(|weight| *weight == 0.0));

        let mut near = mic[..160].to_vec();
        let expected = near.clone();
        canceller.process(&mut near);
        assert_eq!(near, expected);
    }
}
