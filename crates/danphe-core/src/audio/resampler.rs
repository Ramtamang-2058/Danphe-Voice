//! Streaming sample-rate conversion.
//!
//! The implementation is a small linear interpolator with one sample of
//! history. It is deterministic, allocation-light, and has no native
//! dependencies. The [`Resampler`] seam keeps it replaceable with a sinc or
//! rubato-based resampler when higher audio quality is required.

use std::f32::consts::PI;

/// Configuration for a streaming resampler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResamplerConfig {
    pub input_rate: u32,
    pub output_rate: u32,
}

impl ResamplerConfig {
    pub const fn new(input_rate: u32, output_rate: u32) -> Self {
        Self {
            input_rate,
            output_rate,
        }
    }

    /// Output samples produced per input sample.
    pub fn ratio(self) -> f64 {
        self.output_rate as f64 / self.input_rate as f64
    }
}

/// A stateful linear-interpolation resampler.
#[derive(Debug, Clone)]
pub struct LinearResampler {
    config: ResamplerConfig,
    step: f64,
    position: f64,
    total_input: u64,
    previous: Option<f32>,
}

impl LinearResampler {
    pub fn new(input_rate: u32, output_rate: u32) -> Self {
        assert!(input_rate > 0, "input rate must be non-zero");
        assert!(output_rate > 0, "output rate must be non-zero");
        let config = ResamplerConfig::new(input_rate, output_rate);
        Self {
            config,
            step: input_rate as f64 / output_rate as f64,
            position: 0.0,
            total_input: 0,
            previous: None,
        }
    }

    pub fn config(&self) -> ResamplerConfig {
        self.config
    }

    /// Resample a chunk and append the result to `output`.
    ///
    /// The final input sample is retained as interpolation history. Callers
    /// that need every tail sample should append one sample of padding before
    /// the final call, or accept the one-sample delay inherent to streaming.
    pub fn process(&mut self, input: &[f32], output: &mut Vec<f32>) {
        if input.is_empty() {
            return;
        }

        if self.config.input_rate == self.config.output_rate {
            output.extend_from_slice(input);
            self.total_input += input.len() as u64;
            self.previous = input.last().copied();
            self.position = self.total_input as f64;
            return;
        }

        let first_absolute = if self.previous.is_some() {
            self.total_input.saturating_sub(1)
        } else {
            0
        };
        let last_absolute = self.total_input + input.len() as u64 - 1;

        let mut frame = Vec::with_capacity(input.len() + 1);
        if let Some(previous) = self.previous {
            frame.push(previous);
        }
        frame.extend_from_slice(input);

        while self.position < last_absolute as f64 {
            let base = self.position.floor() as u64;
            let fraction = (self.position - base as f64) as f32;
            let index = (base - first_absolute) as usize;
            let a = frame[index];
            let b = frame[index + 1];
            output.push(a + (b - a) * fraction);
            self.position += self.step;
        }

        self.total_input = last_absolute + 1;
        self.previous = input.last().copied();
    }

    /// Convenience wrapper that returns a fresh output vector.
    pub fn process_to_vec(&mut self, input: &[f32]) -> Vec<f32> {
        let capacity = (input.len() as f64 * self.config.ratio()).ceil() as usize + 1;
        let mut output = Vec::with_capacity(capacity);
        self.process(input, &mut output);
        output
    }

    pub fn reset(&mut self) {
        self.position = 0.0;
        self.total_input = 0;
        self.previous = None;
    }
}

/// Generate a mono sine wave for tests and simulation.
pub fn sine_wave(
    sample_rate: u32,
    frequency_hz: f32,
    duration_ms: u32,
    amplitude: f32,
) -> Vec<f32> {
    let count = (sample_rate as u64 * duration_ms as u64 / 1000) as usize;
    (0..count)
        .map(|index| {
            let phase = 2.0 * PI * frequency_hz * index as f32 / sample_rate as f32;
            amplitude * phase.sin()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use approx::assert_relative_eq;

    fn count_zero_crossings(samples: &[f32]) -> usize {
        samples
            .windows(2)
            .filter(|pair| (pair[0] <= 0.0) != (pair[1] <= 0.0))
            .count()
    }

    #[test]
    fn identity_is_lossless() {
        let input = sine_wave(16_000, 440.0, 20, 0.5);
        let mut resampler = LinearResampler::new(16_000, 16_000);
        let output = resampler.process_to_vec(&input);
        assert_eq!(output, input);
    }

    #[test]
    fn constant_signal_survives_upsampling() {
        let input = vec![0.25_f32; 100];
        let mut resampler = LinearResampler::new(8_000, 16_000);
        let output = resampler.process_to_vec(&input);
        assert!(output.len() >= 195, "got {} samples", output.len());
        for sample in output {
            assert_relative_eq!(sample, 0.25, epsilon = 1e-6);
        }
    }

    #[test]
    fn constant_signal_survives_downsampling() {
        let input = vec![-0.5_f32; 100];
        let mut resampler = LinearResampler::new(16_000, 8_000);
        let output = resampler.process_to_vec(&input);
        assert!(
            (49..=51).contains(&output.len()),
            "got {} samples",
            output.len()
        );
        for sample in output {
            assert_relative_eq!(sample, -0.5, epsilon = 1e-6);
        }
    }

    #[test]
    fn streaming_matches_one_shot() {
        let input = sine_wave(48_000, 1_000.0, 200, 0.6);

        let mut one_shot = LinearResampler::new(48_000, 16_000);
        let expected = one_shot.process_to_vec(&input);

        let mut streaming = LinearResampler::new(48_000, 16_000);
        let mut actual = Vec::new();
        for chunk in input.chunks(441) {
            streaming.process(chunk, &mut actual);
        }

        assert!(actual.len() >= expected.len());
        assert_eq!(&actual[..expected.len()], expected.as_slice());
    }

    #[test]
    fn downsampling_preserves_frequency() {
        let input = sine_wave(48_000, 1_000.0, 500, 0.8);
        let mut resampler = LinearResampler::new(48_000, 16_000);
        let output = resampler.process_to_vec(&input);
        let crossings = count_zero_crossings(&output);
        let expected = (1_000.0 * output.len() as f32 / 16_000.0 * 2.0) as usize;
        assert!(
            crossings.abs_diff(expected) <= 4,
            "crossings={crossings} expected~{expected}"
        );
    }

    #[test]
    fn reset_restarts_the_stream() {
        let mut resampler = LinearResampler::new(48_000, 16_000);
        let first = resampler.process_to_vec(&[0.0, 1.0, 0.0, -1.0]);
        resampler.reset();
        let second = resampler.process_to_vec(&[0.0, 1.0, 0.0, -1.0]);
        assert_eq!(first, second);
    }
}
