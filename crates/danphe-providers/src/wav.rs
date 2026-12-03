//! WAV encoding and decoding for provider payloads.
//!
//! STT requests are encoded as 16-bit PCM WAV. TTS responses are decoded from
//! integer or 32-bit float WAV and downmixed to mono.

use std::io::Cursor;

use danphe_core::{AudioBuffer, downmix_to_mono};

/// Errors produced while encoding or decoding WAV audio.
#[derive(Debug, thiserror::Error)]
pub enum WavError {
    #[error("WAV codec error: {0}")]
    Hound(#[from] hound::Error),
    #[error("unsupported WAV layout: {0}")]
    Unsupported(String),
    #[error("WAV stream has no channels")]
    NoChannels,
}

/// Encode a mono float buffer as 16-bit PCM WAV.
pub fn encode_pcm16(audio: &AudioBuffer) -> Result<Vec<u8>, WavError> {
    if audio.sample_rate == 0 {
        return Err(WavError::Unsupported("sample rate is zero".to_string()));
    }

    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: audio.sample_rate,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };

    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = hound::WavWriter::new(&mut cursor, spec)?;
        for sample in &audio.samples {
            let clamped = sample.clamp(-1.0, 1.0);
            let value = (clamped * i16::MAX as f32).round() as i16;
            writer.write_sample(value)?;
        }
        writer.finalize()?;
    }
    Ok(cursor.into_inner())
}

/// Decode a WAV byte stream to a mono float buffer.
pub fn decode_wav(bytes: &[u8]) -> Result<AudioBuffer, WavError> {
    let mut reader = hound::WavReader::new(Cursor::new(bytes))?;
    let spec = reader.spec();
    if spec.channels == 0 {
        return Err(WavError::NoChannels);
    }

    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().collect::<Result<Vec<_>, _>>()?,
        hound::SampleFormat::Int => {
            let scale = 2_f32.powi(i32::from(spec.bits_per_sample) - 1);
            reader
                .samples::<i32>()
                .map(|sample| sample.map(|value| value as f32 / scale))
                .collect::<Result<Vec<_>, _>>()?
        }
    };

    Ok(AudioBuffer::new(
        spec.sample_rate,
        downmix_to_mono(&samples, spec.channels as usize),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use danphe_core::audio::resampler::sine_wave;

    #[test]
    fn round_trips_pcm16() {
        let samples = sine_wave(16_000, 440.0, 100, 0.5);
        let original = AudioBuffer::new(16_000, samples);
        let encoded = encode_pcm16(&original).expect("encode");
        let decoded = decode_wav(&encoded).expect("decode");

        assert_eq!(decoded.sample_rate, 16_000);
        assert_eq!(decoded.samples.len(), original.samples.len());
        for (actual, expected) in decoded.samples.iter().zip(&original.samples) {
            assert!((actual - expected).abs() < 0.001);
        }
    }

    #[test]
    fn decodes_stereo_to_mono() {
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut cursor = Cursor::new(Vec::new());
        {
            let mut writer = hound::WavWriter::new(&mut cursor, spec).expect("writer");
            for value in [16_384_i16, 0, -16_384, 0] {
                writer.write_sample(value).expect("sample");
            }
            writer.finalize().expect("finalize");
        }

        let decoded = decode_wav(&cursor.into_inner()).expect("decode");
        assert_eq!(decoded.samples.len(), 2);
        assert!((decoded.samples[0] - 0.25).abs() < 0.001);
        assert!((decoded.samples[1] + 0.25).abs() < 0.001);
    }

    #[test]
    fn rejects_garbage() {
        assert!(decode_wav(b"not a wav file").is_err());
    }
}
