//! cpal capture/playback engine and shared echo-cancellation handle.

use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample};
use crossbeam_channel::{Receiver, Sender};
use danphe_core::{AudioFormat, EchoCanceller, LinearResampler, NlmsConfig, NlmsEchoCanceller};

use crate::config::AudioConfig;
use crate::playback::{PlaybackEvent, PlaybackHandle};

/// Shared echo canceller touched by input and output callbacks.
#[derive(Clone)]
pub struct SharedEchoCanceller {
    inner: Arc<Mutex<Option<NlmsEchoCanceller>>>,
}

impl SharedEchoCanceller {
    pub fn new(enabled: bool, filter_ms: u32, delay_ms: u32, sample_rate: u32) -> Self {
        let inner = if enabled {
            let filter_len = AudioFormat::new(sample_rate)
                .samples_for_ms(filter_ms)
                .max(1);
            let config = NlmsConfig {
                filter_len,
                ..NlmsConfig::default()
            }
            .with_delay_ms(delay_ms, sample_rate);
            Some(NlmsEchoCanceller::new(config))
        } else {
            None
        };
        Self {
            inner: Arc::new(Mutex::new(inner)),
        }
    }

    pub fn push_reference(&self, samples: &[f32]) {
        if let Ok(mut guard) = self.inner.try_lock() {
            if let Some(canceller) = guard.as_mut() {
                canceller.push_reference(samples);
            }
        }
    }

    pub fn process(&self, samples: &mut [f32]) {
        if let Ok(mut guard) = self.inner.try_lock() {
            if let Some(canceller) = guard.as_mut() {
                canceller.process(samples);
            }
        }
    }
}

pub struct AudioEngine {
    _input: cpal::Stream,
    _output: cpal::Stream,
    pub input_rate: u32,
    pub output_rate: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub name: String,
    pub input: bool,
    pub output: bool,
    pub default_input: bool,
    pub default_output: bool,
}

impl AudioEngine {
    pub fn start(
        config: &AudioConfig,
        aec: SharedEchoCanceller,
        mic_tx: Sender<Vec<f32>>,
    ) -> Result<(Self, PlaybackHandle, Receiver<PlaybackEvent>), AudioError> {
        let host = cpal::default_host();
        let input_device = select_device(&host, config.input_device.as_deref(), true)?;
        let output_device = select_device(&host, config.output_device.as_deref(), false)?;

        let input_supported = input_device.default_input_config()?;
        let input_format = input_supported.sample_format();
        let input_rate = input_supported.sample_rate();
        let input_channels = input_supported.channels();
        let input_config = input_supported.config();
        let output_supported = output_device.default_output_config()?;
        let output_format = output_supported.sample_format();
        let output_rate = output_supported.sample_rate();
        let output_channels = output_supported.channels();
        let output_config = output_supported.config();

        let pipeline_rate = config.sample_rate;
        let (playback, playback_events) = PlaybackHandle::new(output_rate, config.playback_volume);

        let input_aec = aec.clone();
        let mut input_resampler = LinearResampler::new(input_rate, pipeline_rate);
        let input_stream = input_device.build_input_stream_raw(
            input_config,
            input_format,
            move |data, _info| {
                let Some(mut mono) = downmix_data(data, input_channels) else {
                    return;
                };
                input_aec.process(&mut mono);
                let mut resampled = Vec::new();
                input_resampler.process(&mono, &mut resampled);
                if !resampled.is_empty() {
                    let _ = mic_tx.try_send(resampled);
                }
            },
            |error| tracing::error!(%error, "input stream error"),
            None,
        )?;

        let mut reference_resampler = LinearResampler::new(output_rate, pipeline_rate);
        let output_playback = playback.clone();
        let output_aec = aec;
        let output_stream = output_device.build_output_stream_raw(
            output_config,
            output_format,
            move |data, _info| {
                let frames = data.len() / output_channels.max(1) as usize;
                let mut mono = vec![0.0; frames];
                output_playback.fill(&mut mono);
                let reference = reference_resampler.process_to_vec(&mono);
                output_aec.push_reference(&reference);
                write_data(data, &mono, output_channels);
            },
            |error| tracing::error!(%error, "output stream error"),
            None,
        )?;

        input_stream.play()?;
        output_stream.play()?;

        tracing::info!(
            input_rate,
            input_channels,
            output_rate,
            output_channels,
            pipeline_rate,
            "audio engine started"
        );

        let engine = Self {
            _input: input_stream,
            _output: output_stream,
            input_rate,
            output_rate,
        };
        Ok((engine, playback, playback_events))
    }
}

pub fn list_devices() -> Result<Vec<DeviceInfo>, AudioError> {
    let host = cpal::default_host();
    let default_input = host.default_input_device();
    let default_output = host.default_output_device();
    let default_input_name = default_input.as_ref().map(ToString::to_string);
    let default_output_name = default_output.as_ref().map(ToString::to_string);
    let mut devices = Vec::new();
    for device in host.devices()? {
        let name = device.to_string();
        devices.push(DeviceInfo {
            default_input: default_input
                .as_ref()
                .is_some_and(|default| default == &device)
                || default_input_name.as_deref() == Some(name.as_str()),
            default_output: default_output
                .as_ref()
                .is_some_and(|default| default == &device)
                || default_output_name.as_deref() == Some(name.as_str()),
            input: device.supports_input(),
            output: device.supports_output(),
            name,
        });
    }
    Ok(devices)
}

fn select_device(
    host: &cpal::Host,
    wanted: Option<&str>,
    input: bool,
) -> Result<cpal::Device, AudioError> {
    let wanted = wanted.unwrap_or("default").trim();
    if wanted.is_empty() || wanted.eq_ignore_ascii_case("default") {
        let device = if input {
            host.default_input_device()
        } else {
            host.default_output_device()
        };
        return device.ok_or(AudioError::NoDefaultDevice {
            direction: if input { "input" } else { "output" },
        });
    }

    let mut candidates = if input {
        host.input_devices()?.collect::<Vec<_>>()
    } else {
        host.output_devices()?.collect::<Vec<_>>()
    };
    if let Some(index) = candidates
        .iter()
        .position(|device| device.to_string().eq_ignore_ascii_case(wanted))
    {
        return Ok(candidates.swap_remove(index));
    }
    Err(AudioError::DeviceNotFound(wanted.to_string()))
}

fn downmix_data(data: &cpal::Data, channels: u16) -> Option<Vec<f32>> {
    let channels = channels.max(1) as usize;
    macro_rules! convert {
        ($sample:ty) => {
            data.as_slice::<$sample>()
                .map(|samples| downmix(samples, channels))
        };
    }
    match data.sample_format() {
        SampleFormat::I8 => convert!(i8),
        SampleFormat::I16 => convert!(i16),
        SampleFormat::I24 => convert!(cpal::I24),
        SampleFormat::I32 => convert!(i32),
        SampleFormat::I64 => convert!(i64),
        SampleFormat::U8 => convert!(u8),
        SampleFormat::U16 => convert!(u16),
        SampleFormat::U24 => convert!(cpal::U24),
        SampleFormat::U32 => convert!(u32),
        SampleFormat::U64 => convert!(u64),
        SampleFormat::F32 => convert!(f32),
        SampleFormat::F64 => convert!(f64),
        _ => None,
    }
}

fn write_data(data: &mut cpal::Data, mono: &[f32], channels: u16) {
    let channels = channels.max(1) as usize;
    macro_rules! convert {
        ($sample:ty) => {
            if let Some(samples) = data.as_slice_mut::<$sample>() {
                write_mono(samples, mono, channels);
            }
        };
    }
    match data.sample_format() {
        SampleFormat::I8 => convert!(i8),
        SampleFormat::I16 => convert!(i16),
        SampleFormat::I24 => convert!(cpal::I24),
        SampleFormat::I32 => convert!(i32),
        SampleFormat::I64 => convert!(i64),
        SampleFormat::U8 => convert!(u8),
        SampleFormat::U16 => convert!(u16),
        SampleFormat::U24 => convert!(cpal::U24),
        SampleFormat::U32 => convert!(u32),
        SampleFormat::U64 => convert!(u64),
        SampleFormat::F32 => convert!(f32),
        SampleFormat::F64 => convert!(f64),
        _ => {}
    }
}

fn downmix<T>(samples: &[T], channels: usize) -> Vec<f32>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let mut mono = Vec::with_capacity(samples.len() / channels);
    for frame in samples.chunks_exact(channels) {
        let sum: f32 = frame.iter().map(|sample| f32::from_sample(*sample)).sum();
        mono.push(sum / channels as f32);
    }
    mono
}

fn write_mono<T>(samples: &mut [T], mono: &[f32], channels: usize)
where
    T: SizedSample + FromSample<f32>,
{
    for (index, frame) in samples.chunks_mut(channels).enumerate() {
        let value = T::from_sample(mono.get(index).copied().unwrap_or(0.0));
        frame.fill(value);
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    #[error("audio backend error: {0}")]
    Backend(#[from] cpal::Error),
    #[error("no default {direction} device is available")]
    NoDefaultDevice { direction: &'static str },
    #[error("audio device not found: {0}")]
    DeviceNotFound(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downmix_averages_stereo_frames() {
        let samples = [1.0_f32, 0.0, 0.5, 0.5, -1.0, 1.0];
        let mono = downmix(&samples, 2);
        assert_eq!(mono, vec![0.5, 0.5, 0.0]);
    }

    #[test]
    fn write_mono_repeats_each_frame() {
        let mut output = [0_i16; 6];
        write_mono(&mut output, &[0.5, -0.5, 0.0], 2);
        assert!(output[0] > 16_000 && output[1] > 16_000);
        assert!(output[2] < -16_000 && output[3] < -16_000);
        assert_eq!(output[4], 0);
        assert_eq!(output[5], 0);
    }

    #[test]
    fn aec_can_be_disabled() {
        let aec = SharedEchoCanceller::new(false, 32, 0, 16_000);
        let mut samples = vec![0.25; 64];
        aec.push_reference(&samples);
        aec.process(&mut samples);
        assert!(samples.iter().all(|sample| *sample == 0.25));
    }
}
