//! Text-to-speech port and adapters.
//!
//! `OpenAiTts` targets OpenAI-compatible `/v1/audio/speech` servers such as
//! openedai-speech or a local Piper wrapper. `CommandTts` runs a local binary
//! such as Piper directly and reads the WAV it produces.

use std::io::{Read, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use danphe_core::audio::resampler::sine_wave;
use danphe_core::{AudioBuffer, CancelToken};
use serde::Serialize;

use crate::util::{http_client, join_url, sleep_interruptible, truncate_body, with_auth};
use crate::wav;

/// Text-to-speech provider contract.
pub trait Tts: Send + Sync {
    fn synthesize(&self, text: &str, cancel: &CancelToken) -> Result<AudioBuffer, TtsError>;
}

/// Errors produced by TTS adapters.
#[derive(Debug, thiserror::Error)]
pub enum TtsError {
    #[error("text-to-speech request cancelled")]
    Cancelled,
    #[error("text-to-speech HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("text-to-speech server returned HTTP {status}: {body}")]
    Status { status: u16, body: String },
    #[error("text-to-speech command failed with status {status}: {stderr}")]
    CommandFailed { status: String, stderr: String },
    #[error("text-to-speech command timed out")]
    Timeout,
    #[error("text-to-speech process error: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Audio(#[from] wav::WavError),
    #[error("invalid text-to-speech configuration: {0}")]
    Config(String),
}

/// Configuration for an OpenAI-compatible speech endpoint.
#[derive(Debug, Clone)]
pub struct OpenAiTtsConfig {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub voice: String,
    pub timeout: Duration,
}

impl OpenAiTtsConfig {
    pub fn new(
        base_url: impl Into<String>,
        model: impl Into<String>,
        voice: impl Into<String>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            api_key: String::new(),
            model: model.into(),
            voice: voice.into(),
            timeout: Duration::from_secs(20),
        }
    }
}

/// OpenAI-compatible `/v1/audio/speech` adapter.
#[derive(Debug, Clone)]
pub struct OpenAiTts {
    config: OpenAiTtsConfig,
    client: reqwest::blocking::Client,
}

impl OpenAiTts {
    pub fn new(config: OpenAiTtsConfig) -> Result<Self, TtsError> {
        let client = http_client(config.timeout)?;
        Ok(Self { config, client })
    }

    pub fn config(&self) -> &OpenAiTtsConfig {
        &self.config
    }
}

impl Tts for OpenAiTts {
    fn synthesize(&self, text: &str, cancel: &CancelToken) -> Result<AudioBuffer, TtsError> {
        cancel.check().map_err(|_| TtsError::Cancelled)?;

        let body = OpenAiSpeechRequest {
            model: &self.config.model,
            input: text,
            voice: &self.config.voice,
            response_format: "wav",
        };
        let url = join_url(&self.config.base_url, "audio/speech");
        let response = with_auth(self.client.post(url), &self.config.api_key)
            .json(&body)
            .send()?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text()?;
            return Err(TtsError::Status {
                status: status.as_u16(),
                body: truncate_body(&body),
            });
        }
        let bytes = response.bytes()?;
        cancel.check().map_err(|_| TtsError::Cancelled)?;
        Ok(wav::decode_wav(&bytes)?)
    }
}

#[derive(Debug, Serialize)]
struct OpenAiSpeechRequest<'a> {
    model: &'a str,
    input: &'a str,
    voice: &'a str,
    response_format: &'a str,
}

/// Configuration for a local command-based TTS engine.
#[derive(Debug, Clone)]
pub struct CommandTtsConfig {
    pub program: String,
    /// Arguments with optional `{output}` and `{text}` placeholders.
    pub args: Vec<String>,
    /// Write the reply text to the child's stdin.
    pub feed_stdin: bool,
    pub timeout: Duration,
}

impl CommandTtsConfig {
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            feed_stdin: true,
            timeout: Duration::from_secs(20),
        }
    }
}

/// Runs a local TTS command and decodes the WAV it writes.
#[derive(Debug, Clone)]
pub struct CommandTts {
    config: CommandTtsConfig,
}

impl CommandTts {
    pub fn new(config: CommandTtsConfig) -> Result<Self, TtsError> {
        if config.program.trim().is_empty() {
            return Err(TtsError::Config("program must not be empty".to_string()));
        }
        let has_text_placeholder = config.args.iter().any(|arg| arg.contains("{text}"));
        if !config.feed_stdin && !has_text_placeholder {
            return Err(TtsError::Config(
                "feed_stdin is false but no {text} placeholder is present".to_string(),
            ));
        }
        Ok(Self { config })
    }

    pub fn config(&self) -> &CommandTtsConfig {
        &self.config
    }
}

impl Tts for CommandTts {
    fn synthesize(&self, text: &str, cancel: &CancelToken) -> Result<AudioBuffer, TtsError> {
        cancel.check().map_err(|_| TtsError::Cancelled)?;

        let output_file = tempfile::Builder::new()
            .prefix("danphe-tts-")
            .suffix(".wav")
            .tempfile()?;
        let output_path = output_file.path().to_path_buf();
        let output_string = output_path.to_string_lossy().into_owned();

        let mut command = Command::new(&self.config.program);
        for arg in &self.config.args {
            command.arg(
                arg.replace("{output}", &output_string)
                    .replace("{text}", text),
            );
        }
        command.stdout(Stdio::null()).stderr(Stdio::piped());
        if self.config.feed_stdin {
            command.stdin(Stdio::piped());
        } else {
            command.stdin(Stdio::null());
        }

        let mut child = command.spawn()?;
        if self.config.feed_stdin {
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(text.as_bytes())?;
                stdin.write_all(b"\n")?;
            }
        }

        let status = wait_for_child(&mut child, self.config.timeout, cancel)?;
        if !status.success() {
            let stderr = read_stderr(&mut child);
            return Err(TtsError::CommandFailed {
                status: status.to_string(),
                stderr: truncate_body(&stderr),
            });
        }

        let bytes = std::fs::read(&output_path)?;
        cancel.check().map_err(|_| TtsError::Cancelled)?;
        Ok(wav::decode_wav(&bytes)?)
    }
}

fn wait_for_child(
    child: &mut Child,
    timeout: Duration,
    cancel: &CancelToken,
) -> Result<std::process::ExitStatus, TtsError> {
    let deadline = Instant::now() + timeout;
    loop {
        if cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(TtsError::Cancelled);
        }
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(TtsError::Timeout);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn read_stderr(child: &mut Child) -> String {
    let Some(stderr) = child.stderr.as_mut() else {
        return String::new();
    };
    let mut buffer = String::new();
    let _ = stderr.read_to_string(&mut buffer);
    buffer
}

/// Deterministic tone generator used by tests and `--mock` mode.
#[derive(Debug, Clone)]
pub struct MockTts {
    sample_rate: u32,
    amplitude: f32,
    delay: Duration,
}

impl Default for MockTts {
    fn default() -> Self {
        Self {
            sample_rate: 24_000,
            amplitude: 0.15,
            delay: Duration::ZERO,
        }
    }
}

impl MockTts {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    pub fn with_sample_rate(mut self, sample_rate: u32) -> Self {
        self.sample_rate = sample_rate;
        self
    }
}

impl Tts for MockTts {
    fn synthesize(&self, text: &str, cancel: &CancelToken) -> Result<AudioBuffer, TtsError> {
        if !self.delay.is_zero() {
            sleep_interruptible(self.delay, cancel).map_err(|_| TtsError::Cancelled)?;
        }
        cancel.check().map_err(|_| TtsError::Cancelled)?;

        let words = text
            .split_whitespace()
            .filter(|word| !word.is_empty())
            .count();
        let duration_ms = (words.max(2) as u32 * 220).clamp(400, 4_000);
        let samples = sine_wave(self.sample_rate, 220.0, duration_ms, self.amplitude);
        Ok(AudioBuffer::new(self.sample_rate, samples))
    }
}

/// Check that a configured command can be resolved without running it.
pub fn command_exists(program: &str) -> bool {
    let candidate = Path::new(program);
    if candidate.is_absolute() {
        return candidate.is_file();
    }
    std::env::var_os("PATH").is_some_and(|paths| {
        std::env::split_paths(&paths).any(|directory| directory.join(program).is_file())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_tts_generates_audio_and_honours_cancel() {
        let tts = MockTts::new();
        let cancel = CancelToken::new();
        let audio = tts.synthesize("Please take a seat.", &cancel).unwrap();
        assert_eq!(audio.sample_rate, 24_000);
        assert!(audio.duration_ms() >= 400.0);

        cancel.cancel();
        assert!(matches!(
            tts.synthesize("Please take a seat.", &cancel),
            Err(TtsError::Cancelled)
        ));
    }

    #[test]
    fn command_config_is_validated() {
        let mut config = CommandTtsConfig::new("");
        assert!(matches!(
            CommandTts::new(config.clone()),
            Err(TtsError::Config(_))
        ));

        config.program = "piper".to_string();
        config.feed_stdin = false;
        assert!(matches!(
            CommandTts::new(config.clone()),
            Err(TtsError::Config(_))
        ));

        config.args = vec!["--text".to_string(), "{text}".to_string()];
        assert!(CommandTts::new(config).is_ok());
    }
}
