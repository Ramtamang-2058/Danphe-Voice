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

/// Replace streaming WAV placeholders (`0xFFFFFFFF`) with real chunk sizes.
///
/// Some TTS servers (including OpenAI's speech endpoint) stream a WAV header
/// before the length is known. `hound` rejects those headers, so patch them in
/// a copy when their sizes are unknown or larger than the payload.
fn normalize_streaming_wav(bytes: &[u8]) -> Option<Vec<u8>> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }

    let mut data = bytes.to_vec();
    let mut changed = false;
    let riff_size = u32::from_le_bytes(data[4..8].try_into().ok()?);
    let real_riff_size = data.len().saturating_sub(8) as u32;
    if riff_size == u32::MAX || riff_size as usize > data.len().saturating_sub(8) {
        data[4..8].copy_from_slice(&real_riff_size.to_le_bytes());
        changed = true;
    }

    let mut position = 12usize;
    while position + 8 <= data.len() {
        let id = &data[position..position + 4];
        let size = u32::from_le_bytes(data[position + 4..position + 8].try_into().ok()?);
        if id == b"data" {
            let available = data.len() - (position + 8);
            if size == u32::MAX || size as usize > available {
                data[position + 4..position + 8].copy_from_slice(&(available as u32).to_le_bytes());
                changed = true;
            }
            break;
        }
        let next = position
            .checked_add(8)
            .and_then(|value| value.checked_add(size as usize))
            .and_then(|value| value.checked_add(size as usize & 1))?;
        if next > data.len() {
            break;
        }
        position = next;
    }

    changed.then_some(data)
}

/// Decode a WAV byte stream to a mono float buffer.
pub fn decode_wav(bytes: &[u8]) -> Result<AudioBuffer, WavError> {
    let normalized = normalize_streaming_wav(bytes);
    let bytes = normalized.as_deref().unwrap_or(bytes);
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
    fn decodes_wav_with_streaming_placeholder_sizes() {
        let samples = sine_wave(16_000, 440.0, 100, 0.5);
        let original = AudioBuffer::new(16_000, samples);
        let mut encoded = encode_pcm16(&original).expect("encode");
        let data_position = encoded
            .windows(4)
            .position(|window| window == b"data")
            .expect("data chunk");
        encoded[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        encoded[data_position + 4..data_position + 8].copy_from_slice(&u32::MAX.to_le_bytes());

        let decoded = decode_wav(&encoded).expect("decode");
        assert_eq!(decoded.sample_rate, 16_000);
        assert_eq!(decoded.samples.len(), original.samples.len());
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
