//! Speech-to-text port and adapters.
//!
//! The network adapters target OpenAI-compatible transcription endpoints
//! (faster-whisper-server, vLLM, and similar) plus the whisper.cpp server
//! endpoint. Both are self-hostable, so no hosted vendor account is required.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use danphe_core::{AudioBuffer, CancelToken};
use serde::Deserialize;

use crate::util::{http_client, join_url, sleep_interruptible, truncate_body, with_auth};
use crate::wav;

/// Result of a speech-to-text request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transcript {
    pub text: String,
    pub language: Option<String>,
}

impl Transcript {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into().trim().to_string(),
            language: None,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Count spoken words, ignoring punctuation-only tokens.
    pub fn words(&self) -> usize {
        self.text
            .split_whitespace()
            .filter(|word| word.chars().any(char::is_alphanumeric))
            .count()
    }
}

/// Speech-to-text provider contract.
pub trait Stt: Send + Sync {
    fn transcribe(&self, audio: &AudioBuffer, cancel: &CancelToken)
    -> Result<Transcript, SttError>;
}

/// Errors produced by STT adapters.
#[derive(Debug, thiserror::Error)]
pub enum SttError {
    #[error("speech-to-text request cancelled")]
    Cancelled,
    #[error("speech-to-text HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("speech-to-text server returned HTTP {status}: {body}")]
    Status { status: u16, body: String },
    #[error("invalid speech-to-text response: {0}")]
    Response(String),
    #[error(transparent)]
    Audio(#[from] wav::WavError),
}

/// Configuration for an OpenAI-compatible transcription endpoint.
#[derive(Debug, Clone)]
pub struct OpenAiSttConfig {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub language: Option<String>,
    /// Optional vocabulary/style hint for names, places, and domain terms.
    pub prompt: Option<String>,
    pub timeout: Duration,
}

impl OpenAiSttConfig {
    pub fn new(base_url: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            api_key: String::new(),
            model: model.into(),
            language: None,
            prompt: None,
            timeout: Duration::from_secs(15),
        }
    }
}

/// OpenAI-compatible `/v1/audio/transcriptions` adapter.
#[derive(Debug, Clone)]
pub struct OpenAiStt {
    config: OpenAiSttConfig,
    client: reqwest::blocking::Client,
}

impl OpenAiStt {
    pub fn new(config: OpenAiSttConfig) -> Result<Self, SttError> {
        let client = http_client(config.timeout)?;
        Ok(Self { config, client })
    }

    pub fn config(&self) -> &OpenAiSttConfig {
        &self.config
    }
}

impl Stt for OpenAiStt {
    fn transcribe(
        &self,
        audio: &AudioBuffer,
        cancel: &CancelToken,
    ) -> Result<Transcript, SttError> {
        cancel.check().map_err(|_| SttError::Cancelled)?;
        let encoded = wav::encode_pcm16(audio)?;
        cancel.check().map_err(|_| SttError::Cancelled)?;

        let mut form = reqwest::blocking::multipart::Form::new()
            .part(
                "file",
                reqwest::blocking::multipart::Part::bytes(encoded)
                    .file_name("audio.wav")
                    .mime_str("audio/wav")?,
            )
            .text("model", self.config.model.clone())
            .text("response_format", "json");
        if let Some(language) = &self.config.language {
            form = form.text("language", language.clone());
        }
        if let Some(prompt) = &self.config.prompt {
            form = form.text("prompt", prompt.clone());
        }

        let url = join_url(&self.config.base_url, "audio/transcriptions");
        let request = with_auth(self.client.post(url), &self.config.api_key).multipart(form);
        let response = request.send()?;
        let status = response.status();
        let body = response.text()?;
        if !status.is_success() {
            return Err(SttError::Status {
                status: status.as_u16(),
                body: truncate_body(&body),
            });
        }
        cancel.check().map_err(|_| SttError::Cancelled)?;

        let parsed: TranscriptResponse = serde_json::from_str(&body)
            .map_err(|error| SttError::Response(format!("{error}: {}", truncate_body(&body))))?;
        Ok(Transcript {
            text: parsed.text.trim().to_string(),
            language: parsed.language,
        })
    }
}

/// Configuration for a whisper.cpp server.
#[derive(Debug, Clone)]
pub struct WhisperCppConfig {
    /// Base server URL without the `/inference` path.
    pub base_url: String,
    pub language: Option<String>,
    pub timeout: Duration,
}

impl WhisperCppConfig {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            language: None,
            timeout: Duration::from_secs(15),
        }
    }
}

/// whisper.cpp `/inference` adapter.
#[derive(Debug, Clone)]
pub struct WhisperCppStt {
    config: WhisperCppConfig,
    client: reqwest::blocking::Client,
}

impl WhisperCppStt {
    pub fn new(config: WhisperCppConfig) -> Result<Self, SttError> {
        let client = http_client(config.timeout)?;
        Ok(Self { config, client })
    }
}

impl Stt for WhisperCppStt {
    fn transcribe(
        &self,
        audio: &AudioBuffer,
        cancel: &CancelToken,
    ) -> Result<Transcript, SttError> {
        cancel.check().map_err(|_| SttError::Cancelled)?;
        let encoded = wav::encode_pcm16(audio)?;
        cancel.check().map_err(|_| SttError::Cancelled)?;

        let mut form = reqwest::blocking::multipart::Form::new()
            .part(
                "file",
                reqwest::blocking::multipart::Part::bytes(encoded)
                    .file_name("audio.wav")
                    .mime_str("audio/wav")?,
            )
            .text("response_format", "json")
            .text("temperature", "0.0");
        if let Some(language) = &self.config.language {
            form = form.text("language", language.clone());
        }

        let url = join_url(&self.config.base_url, "inference");
        let response = self.client.post(url).multipart(form).send()?;
        let status = response.status();
        let body = response.text()?;
        if !status.is_success() {
            return Err(SttError::Status {
                status: status.as_u16(),
                body: truncate_body(&body),
            });
        }
        cancel.check().map_err(|_| SttError::Cancelled)?;

        let parsed: TranscriptResponse = serde_json::from_str(&body)
            .map_err(|error| SttError::Response(format!("{error}: {}", truncate_body(&body))))?;
        Ok(Transcript {
            text: parsed.text.trim().to_string(),
            language: parsed.language,
        })
    }
}

#[derive(Debug, Deserialize)]
struct TranscriptResponse {
    text: String,
    #[serde(default)]
    language: Option<String>,
}

/// Deterministic STT adapter for tests and `--mock` mode.
#[derive(Debug)]
pub struct MockStt {
    responses: Mutex<VecDeque<Transcript>>,
    fallback: Transcript,
    delay: Duration,
}

impl MockStt {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            responses: Mutex::new(VecDeque::new()),
            fallback: Transcript::new(text),
            delay: Duration::ZERO,
        }
    }

    pub fn scripted<I, S>(texts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let responses = texts.into_iter().map(Transcript::new).collect();
        Self {
            responses: Mutex::new(responses),
            fallback: Transcript::new("I need some help."),
            delay: Duration::ZERO,
        }
    }

    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

impl Stt for MockStt {
    fn transcribe(
        &self,
        _audio: &AudioBuffer,
        cancel: &CancelToken,
    ) -> Result<Transcript, SttError> {
        if !self.delay.is_zero() {
            sleep_interruptible(self.delay, cancel).map_err(|_| SttError::Cancelled)?;
        }
        cancel.check().map_err(|_| SttError::Cancelled)?;
        let mut responses = self
            .responses
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Ok(responses
            .pop_front()
            .unwrap_or_else(|| self.fallback.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use danphe_core::AudioBuffer;

    fn silence() -> AudioBuffer {
        AudioBuffer::silence(16_000, 100)
    }

    #[test]
    fn transcript_counts_words() {
        let transcript = Transcript::new("  I have an appointment.  ");
        assert_eq!(transcript.words(), 4);
        assert_eq!(Transcript::new("...").words(), 0);
        assert!(Transcript::new("").is_empty());
    }

    #[test]
    fn mock_returns_scripted_responses_in_order() {
        let stt = MockStt::scripted(["first", "second"]);
        let cancel = CancelToken::new();
        assert_eq!(stt.transcribe(&silence(), &cancel).unwrap().text, "first");
        assert_eq!(stt.transcribe(&silence(), &cancel).unwrap().text, "second");
        assert_eq!(
            stt.transcribe(&silence(), &cancel).unwrap().text,
            "I need some help."
        );
    }

    #[test]
    fn mock_stops_when_cancelled() {
        let stt = MockStt::new("hello").with_delay(Duration::from_secs(1));
        let cancel = CancelToken::new();
        cancel.cancel();
        let error = stt.transcribe(&silence(), &cancel).unwrap_err();
        assert!(matches!(error, SttError::Cancelled));
    }
}
