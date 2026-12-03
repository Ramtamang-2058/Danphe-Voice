//! Provider ports and adapters for Danphe Voice.
//!
//! Adapters are intentionally vendor-neutral. The first implementations speak
//! OpenAI-compatible HTTP, which covers local Whisper, Ollama, llama.cpp, vLLM,
//! Piper wrappers, and other self-hosted stacks.

pub mod llm;
pub mod stt;
pub mod tts;
pub mod wav;

mod util;

pub use llm::{
    ChatMessage, ChatRequest, ChatResponse, ChatRole, Llm, LlmError, MockLlm, OpenAiLlm,
    OpenAiLlmConfig,
};
pub use stt::{
    MockStt, OpenAiStt, OpenAiSttConfig, Stt, SttError, Transcript, WhisperCppConfig, WhisperCppStt,
};
pub use tts::{CommandTts, CommandTtsConfig, MockTts, OpenAiTts, OpenAiTtsConfig, Tts, TtsError};
pub use wav::{WavError, decode_wav, encode_pcm16};
