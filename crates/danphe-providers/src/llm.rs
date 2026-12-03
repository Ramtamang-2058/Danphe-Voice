//! Large-language-model port and adapters.
//!
//! [`OpenAiLlm`] speaks the OpenAI-compatible `/v1/chat/completions` shape,
//! which is implemented by Ollama, llama.cpp server, vLLM, LM Studio, and many
//! hosted providers. The core pipeline never depends on a specific vendor.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use danphe_core::CancelToken;
use serde::{Deserialize, Serialize};

use crate::util::{http_client, join_url, sleep_interruptible, truncate_body, with_auth};

/// Conversation role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChatRole {
    System,
    User,
    Assistant,
}

impl ChatRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }
}

/// One message in the conversation history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: ChatRole,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::System,
            content: content.into(),
        }
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::User,
            content: content.into(),
        }
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: ChatRole::Assistant,
            content: content.into(),
        }
    }
}

/// A chat completion request.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatRequest {
    pub messages: Vec<ChatMessage>,
    pub temperature: f32,
    pub max_tokens: u32,
}

impl ChatRequest {
    pub fn new(messages: Vec<ChatMessage>) -> Self {
        Self {
            messages,
            temperature: 0.4,
            max_tokens: 160,
        }
    }

    pub fn with_sampling(mut self, temperature: f32, max_tokens: u32) -> Self {
        self.temperature = temperature;
        self.max_tokens = max_tokens;
        self
    }
}

/// A chat completion response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatResponse {
    pub text: String,
}

/// LLM provider contract.
pub trait Llm: Send + Sync {
    fn complete(
        &self,
        request: &ChatRequest,
        cancel: &CancelToken,
    ) -> Result<ChatResponse, LlmError>;
}

/// Errors produced by LLM adapters.
#[derive(Debug, thiserror::Error)]
pub enum LlmError {
    #[error("language-model request cancelled")]
    Cancelled,
    #[error("language-model HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("language-model server returned HTTP {status}: {body}")]
    Status { status: u16, body: String },
    #[error("invalid language-model response: {0}")]
    Response(String),
}

/// Configuration for an OpenAI-compatible chat endpoint.
#[derive(Debug, Clone)]
pub struct OpenAiLlmConfig {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub timeout: Duration,
}

impl OpenAiLlmConfig {
    pub fn new(base_url: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            api_key: String::new(),
            model: model.into(),
            timeout: Duration::from_secs(30),
        }
    }
}

/// OpenAI-compatible chat-completions adapter.
#[derive(Debug, Clone)]
pub struct OpenAiLlm {
    config: OpenAiLlmConfig,
    client: reqwest::blocking::Client,
}

impl OpenAiLlm {
    pub fn new(config: OpenAiLlmConfig) -> Result<Self, LlmError> {
        let client = http_client(config.timeout)?;
        Ok(Self { config, client })
    }

    pub fn config(&self) -> &OpenAiLlmConfig {
        &self.config
    }
}

impl Llm for OpenAiLlm {
    fn complete(
        &self,
        request: &ChatRequest,
        cancel: &CancelToken,
    ) -> Result<ChatResponse, LlmError> {
        cancel.check().map_err(|_| LlmError::Cancelled)?;

        let body = OpenAiChatRequest {
            model: &self.config.model,
            messages: &request.messages,
            temperature: request.temperature,
            max_tokens: request.max_tokens,
            stream: false,
        };
        let url = join_url(&self.config.base_url, "chat/completions");
        let response = with_auth(self.client.post(url), &self.config.api_key)
            .json(&body)
            .send()?;
        let status = response.status();
        let response_body = response.text()?;
        if !status.is_success() {
            return Err(LlmError::Status {
                status: status.as_u16(),
                body: truncate_body(&response_body),
            });
        }
        cancel.check().map_err(|_| LlmError::Cancelled)?;

        let parsed: OpenAiChatResponse = serde_json::from_str(&response_body).map_err(|error| {
            LlmError::Response(format!("{error}: {}", truncate_body(&response_body)))
        })?;
        let text = parsed
            .choices
            .into_iter()
            .next()
            .and_then(|choice| choice.message.content)
            .ok_or_else(|| {
                LlmError::Response("response contained no message content".to_string())
            })?;

        Ok(ChatResponse {
            text: text.trim().to_string(),
        })
    }
}

#[derive(Debug, Serialize)]
struct OpenAiChatRequest<'a> {
    model: &'a str,
    messages: &'a [ChatMessage],
    temperature: f32,
    max_tokens: u32,
    stream: bool,
}

#[derive(Debug, Deserialize)]
struct OpenAiChatResponse {
    choices: Vec<OpenAiChoice>,
}

#[derive(Debug, Deserialize)]
struct OpenAiChoice {
    message: OpenAiResponseMessage,
}

#[derive(Debug, Deserialize)]
struct OpenAiResponseMessage {
    content: Option<String>,
}

/// Deterministic LLM adapter for tests and `--mock` mode.
#[derive(Debug)]
pub struct MockLlm {
    responses: Mutex<VecDeque<String>>,
    fallback: String,
    delay: Duration,
    requests: Mutex<Vec<ChatRequest>>,
}

impl MockLlm {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            responses: Mutex::new(VecDeque::new()),
            fallback: text.into(),
            delay: Duration::ZERO,
            requests: Mutex::new(Vec::new()),
        }
    }

    pub fn scripted<I, S>(texts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            responses: Mutex::new(texts.into_iter().map(Into::into).collect()),
            fallback: "How can I help you today?".to_string(),
            delay: Duration::ZERO,
            requests: Mutex::new(Vec::new()),
        }
    }

    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    pub fn received_requests(&self) -> Vec<ChatRequest> {
        self.requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl Llm for MockLlm {
    fn complete(
        &self,
        request: &ChatRequest,
        cancel: &CancelToken,
    ) -> Result<ChatResponse, LlmError> {
        if !self.delay.is_zero() {
            sleep_interruptible(self.delay, cancel).map_err(|_| LlmError::Cancelled)?;
        }
        cancel.check().map_err(|_| LlmError::Cancelled)?;

        self.requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(request.clone());

        let mut responses = self
            .responses
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Ok(ChatResponse {
            text: responses
                .pop_front()
                .unwrap_or_else(|| self.fallback.clone()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roles_serialise_lowercase() {
        let message = ChatMessage::system("be brief");
        let json = serde_json::to_string(&message).unwrap();
        assert!(json.contains("\"role\":\"system\""));
    }

    #[test]
    fn mock_returns_scripted_responses() {
        let llm = MockLlm::scripted(["first", "second"]);
        let request = ChatRequest::new(vec![ChatMessage::user("hello")]);
        let cancel = CancelToken::new();
        assert_eq!(llm.complete(&request, &cancel).unwrap().text, "first");
        assert_eq!(llm.complete(&request, &cancel).unwrap().text, "second");
        assert_eq!(llm.received_requests().len(), 2);
    }

    #[test]
    fn mock_stops_when_cancelled() {
        let llm = MockLlm::new("hello").with_delay(Duration::from_secs(1));
        let request = ChatRequest::new(vec![ChatMessage::user("hello")]);
        let cancel = CancelToken::new();
        cancel.cancel();
        assert!(matches!(
            llm.complete(&request, &cancel),
            Err(LlmError::Cancelled)
        ));
    }

    #[test]
    fn parses_openai_shape() {
        let json = r#"{"choices":[{"message":{"role":"assistant","content":" hello "}}]}"#;
        let parsed: OpenAiChatResponse = serde_json::from_str(json).unwrap();
        assert_eq!(
            parsed.choices[0].message.content.as_deref(),
            Some(" hello ")
        );
    }
}
