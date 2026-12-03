//! Audio containers and sample helpers shared by the speech pipeline.

pub mod resampler;

pub use resampler::LinearResampler;

/// Internal pipeline sample rate for VAD, STT, and control logic.
pub const PIPELINE_SAMPLE_RATE: u32 = 16_000;

/// Description of a mono audio stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioFormat {
    pub sample_rate: u32,
}

impl AudioFormat {
    pub const fn new(sample_rate: u32) -> Self {
        Self { sample_rate }
    }

    pub const fn pipeline() -> Self {
        Self::new(PIPELINE_SAMPLE_RATE)
    }

    pub fn duration_ms(self, sample_count: usize) -> f64 {
        sample_count as f64 * 1000.0 / self.sample_rate as f64
    }

    pub fn samples_for_ms(self, duration_ms: u32) -> usize {
        (self.sample_rate as u64 * duration_ms as u64 / 1000) as usize
    }
}

/// A mono, 32-bit float audio buffer.
///
/// Sample values are expected to be in the nominal `-1.0..=1.0` range. Values
/// outside the range are preserved rather than clamped so callers can decide
/// where limiting belongs.
#[derive(Debug, Clone, PartialEq)]
pub struct AudioBuffer {
    pub sample_rate: u32,
    pub samples: Vec<f32>,
}

impl AudioBuffer {
    pub fn new(sample_rate: u32, samples: Vec<f32>) -> Self {
        Self {
            sample_rate,
            samples,
        }
    }

    pub fn silence(sample_rate: u32, duration_ms: u32) -> Self {
        let format = AudioFormat::new(sample_rate);
        Self::new(sample_rate, vec![0.0; format.samples_for_ms(duration_ms)])
    }

    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    pub fn duration_ms(&self) -> f64 {
        AudioFormat::new(self.sample_rate).duration_ms(self.samples.len())
    }

    pub fn rms(&self) -> f32 {
        rms(&self.samples)
    }

    pub fn rms_dbfs(&self) -> f32 {
        rms_dbfs(&self.samples)
    }

    pub fn trimmed(mut self, start_ms: u32, end_ms: u32) -> Self {
        let format = AudioFormat::new(self.sample_rate);
        let start = format.samples_for_ms(start_ms).min(self.samples.len());
        let end = format.samples_for_ms(end_ms).min(self.samples.len());
        self.samples = if start < end {
            self.samples[start..end].to_vec()
        } else {
            Vec::new()
        };
        self
    }
}

/// Root-mean-square amplitude of a sample slice.
pub fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f32 = samples.iter().map(|sample| sample * sample).sum();
    (sum / samples.len() as f32).sqrt()
}

/// Root-mean-square level in dBFS. Silence is reported as `-100 dB`.
pub fn rms_dbfs(samples: &[f32]) -> f32 {
    let level = rms(samples);
    if level <= f32::EPSILON {
        -100.0
    } else {
        linear_to_db(level)
    }
}

/// Peak absolute amplitude of a sample slice.
pub fn peak(samples: &[f32]) -> f32 {
    samples
        .iter()
        .fold(0.0_f32, |peak, sample| peak.max(sample.abs()))
}

pub fn db_to_linear(db: f32) -> f32 {
    10.0_f32.powf(db / 20.0)
}

pub fn linear_to_db(linear: f32) -> f32 {
    20.0 * linear.max(f32::EPSILON).log10()
}

/// Convert an interleaved multi-channel buffer to mono by averaging channels.
pub fn downmix_to_mono(interleaved: &[f32], channels: usize) -> Vec<f32> {
    if channels <= 1 {
        return interleaved.to_vec();
    }
    let frames = interleaved.len() / channels;
    let mut mono = Vec::with_capacity(frames);
    for frame in interleaved.chunks_exact(channels) {
        let sum: f32 = frame.iter().sum();
        mono.push(sum / channels as f32);
    }
    mono
}

#[cfg(test)]
mod tests {
    use super::*;
    use approx::assert_relative_eq;

    #[test]
    fn silence_has_floor_level() {
        let buffer = AudioBuffer::silence(16_000, 100);
        assert_eq!(buffer.samples.len(), 1600);
        assert_eq!(buffer.rms_dbfs(), -100.0);
    }

    #[test]
    fn db_round_trip() {
        for db in [-60.0, -20.0, -6.0, 0.0] {
            assert_relative_eq!(linear_to_db(db_to_linear(db)), db, epsilon = 1e-4);
        }
    }

    #[test]
    fn downmix_averages_channels() {
        let mono = downmix_to_mono(&[1.0, 0.0, 0.5, 0.5], 2);
        assert_eq!(mono, vec![0.5, 0.5]);
    }

    #[test]
    fn duration_helpers_are_consistent() {
        let format = AudioFormat::pipeline();
        assert_eq!(format.samples_for_ms(20), 320);
        assert_relative_eq!(format.duration_ms(320), 20.0, epsilon = 1e-9);
    }
}
