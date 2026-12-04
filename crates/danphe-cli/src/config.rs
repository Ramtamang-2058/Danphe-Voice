//! Runtime configuration loading and provider construction.

use std::path::Path;
use std::time::Duration;

use danphe_providers::{
    CommandTts, CommandTtsConfig, Llm, MockLlm, MockStt, MockTts, OpenAiLlm, OpenAiLlmConfig,
    OpenAiStt, OpenAiSttConfig, OpenAiTts, OpenAiTtsConfig, Stt, Tts, WhisperCppConfig,
    WhisperCppStt,
};
use serde::Deserialize;

/// Provider bundle used by the conversation engine.
pub struct Providers {
    pub stt: Box<dyn Stt>,
    pub llm: Box<dyn Llm>,
    pub tts: Box<dyn Tts>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RunConfig {
    pub agent: AgentConfig,
    #[serde(default)]
    pub full_duplex: FullDuplexConfig,
    #[serde(default)]
    pub audio: AudioConfig,
    pub stt: SttConfig,
    pub llm: LlmConfig,
    pub tts: TtsConfig,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AgentConfig {
    #[serde(default = "default_agent_name")]
    pub name: String,
    pub system_prompt: String,
    #[serde(default = "default_history_messages")]
    pub max_history_messages: usize,
    #[serde(default = "default_temperature")]
    pub temperature: f32,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: u32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FullDuplexConfig {
    #[serde(default = "default_voice_threshold")]
    pub voice_threshold: f32,
    #[serde(default = "default_vad_silence_ms")]
    pub vad_silence_ms: u32,
    #[serde(default = "default_true")]
    pub denoise_enabled: bool,
    #[serde(default = "default_noise_gate_snr_db")]
    pub noise_gate_snr_db: f32,
    #[serde(default = "default_aec_enabled")]
    pub echo_cancellation_enabled: bool,
    #[serde(default = "default_aec_filter_ms")]
    pub echo_filter_ms: u32,
    #[serde(default)]
    pub echo_delay_ms: u32,
    #[serde(default = "default_true")]
    pub barge_in_enabled: bool,
    #[serde(default = "default_true")]
    pub barge_in_during_thinking: bool,
    #[serde(default = "default_barge_in_ms")]
    pub barge_in_ms: u32,
    #[serde(default = "default_barge_in_words")]
    pub barge_in_words: u32,
    #[serde(default = "default_double_start_ms")]
    pub double_start_window_ms: u32,
    #[serde(default = "default_backchannel_max_ms")]
    pub backchannel_max_ms: u32,
    #[serde(default = "default_min_utterance_ms")]
    pub min_utterance_ms: u32,
}

impl Default for FullDuplexConfig {
    fn default() -> Self {
        Self {
            voice_threshold: default_voice_threshold(),
            vad_silence_ms: default_vad_silence_ms(),
            denoise_enabled: true,
            noise_gate_snr_db: default_noise_gate_snr_db(),
            echo_cancellation_enabled: true,
            echo_filter_ms: default_aec_filter_ms(),
            echo_delay_ms: 0,
            barge_in_enabled: true,
            barge_in_during_thinking: true,
            barge_in_ms: default_barge_in_ms(),
            barge_in_words: default_barge_in_words(),
            double_start_window_ms: default_double_start_ms(),
            backchannel_max_ms: default_backchannel_max_ms(),
            min_utterance_ms: default_min_utterance_ms(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct AudioConfig {
    #[serde(default)]
    pub input_device: Option<String>,
    #[serde(default)]
    pub output_device: Option<String>,
    #[serde(default = "default_sample_rate")]
    pub sample_rate: u32,
    #[serde(default = "default_frame_ms")]
    pub frame_ms: u32,
    #[serde(default = "default_pre_roll_ms")]
    pub pre_roll_ms: u32,
    #[serde(default = "default_max_utterance_ms")]
    pub max_utterance_ms: u32,
    #[serde(default = "default_volume")]
    pub playback_volume: f32,
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            input_device: None,
            output_device: None,
            sample_rate: default_sample_rate(),
            frame_ms: default_frame_ms(),
            pre_roll_ms: default_pre_roll_ms(),
            max_utterance_ms: default_max_utterance_ms(),
            playback_volume: default_volume(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case")]
pub enum SttConfig {
    Mock,
    #[serde(rename = "openai_compatible", alias = "openai")]
    OpenAiCompatible {
        base_url: String,
        #[serde(default)]
        api_key: String,
        model: String,
        #[serde(default)]
        language: Option<String>,
        #[serde(default)]
        prompt: Option<String>,
        #[serde(default = "default_stt_timeout_secs")]
        timeout_secs: u64,
    },
    #[serde(rename = "whisper_cpp", alias = "whisper-cpp")]
    WhisperCpp {
        base_url: String,
        #[serde(default)]
        language: Option<String>,
        #[serde(default = "default_stt_timeout_secs")]
        timeout_secs: u64,
    },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case")]
pub enum LlmConfig {
    Mock {
        #[serde(default)]
        canned_reply: Option<String>,
    },
    #[serde(rename = "openai_compatible", alias = "openai")]
    OpenAiCompatible {
        base_url: String,
        #[serde(default)]
        api_key: String,
        model: String,
        #[serde(default = "default_llm_timeout_secs")]
        timeout_secs: u64,
    },
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "provider", rename_all = "snake_case")]
pub enum TtsConfig {
    Mock,
    #[serde(rename = "openai_compatible", alias = "openai")]
    OpenAiCompatible {
        base_url: String,
        #[serde(default)]
        api_key: String,
        model: String,
        voice: String,
        #[serde(default = "default_tts_timeout_secs")]
        timeout_secs: u64,
    },
    Command {
        program: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default = "default_true")]
        feed_stdin: bool,
        #[serde(default = "default_tts_timeout_secs")]
        timeout_secs: u64,
    },
}

fn default_agent_name() -> String {
    "Danphe Front Desk".to_string()
}

fn default_history_messages() -> usize {
    20
}

fn default_temperature() -> f32 {
    0.2
}

fn default_max_tokens() -> u32 {
    160
}

fn default_voice_threshold() -> f32 {
    0.012
}

fn default_vad_silence_ms() -> u32 {
    700
}

fn default_true() -> bool {
    true
}

fn default_noise_gate_snr_db() -> f32 {
    6.0
}

fn default_aec_enabled() -> bool {
    true
}

fn default_aec_filter_ms() -> u32 {
    32
}

fn default_barge_in_ms() -> u32 {
    500
}

fn default_barge_in_words() -> u32 {
    3
}

fn default_double_start_ms() -> u32 {
    350
}

fn default_backchannel_max_ms() -> u32 {
    250
}

fn default_min_utterance_ms() -> u32 {
    300
}

fn default_sample_rate() -> u32 {
    16_000
}

fn default_frame_ms() -> u32 {
    20
}

fn default_pre_roll_ms() -> u32 {
    300
}

fn default_max_utterance_ms() -> u32 {
    20_000
}

fn default_volume() -> f32 {
    1.0
}

fn default_llm_timeout_secs() -> u64 {
    30
}

fn default_stt_timeout_secs() -> u64 {
    15
}

fn default_tts_timeout_secs() -> u64 {
    20
}

/// Resolve a `${VAR}` reference so API keys can stay out of tracked files.
fn resolve_api_key(value: &str) -> Result<String, ConfigError> {
    let value = value.trim();
    if let Some(name) = value
        .strip_prefix("${")
        .and_then(|rest| rest.strip_suffix('}'))
    {
        std::env::var(name)
            .map_err(|_| ConfigError::Invalid(format!("environment variable {name} is not set")))
    } else {
        Ok(value.to_string())
    }
}

impl RunConfig {
    pub fn from_toml_str(raw: &str) -> Result<Self, ConfigError> {
        let config: Self = toml::from_str(raw)?;
        config.validate()?;
        Ok(config)
    }

    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let raw = std::fs::read_to_string(path.as_ref())?;
        Self::from_toml_str(&raw)
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        if self.agent.system_prompt.trim().is_empty() {
            return Err(ConfigError::Invalid(
                "agent.system_prompt must not be empty".to_string(),
            ));
        }
        if self.audio.sample_rate < 8_000 || self.audio.sample_rate > 96_000 {
            return Err(ConfigError::Invalid(
                "audio.sample_rate must be between 8000 and 96000".to_string(),
            ));
        }
        if !(10..=100).contains(&self.audio.frame_ms) {
            return Err(ConfigError::Invalid(
                "audio.frame_ms must be between 10 and 100".to_string(),
            ));
        }
        if self.full_duplex.barge_in_enabled && self.full_duplex.barge_in_ms == 0 {
            return Err(ConfigError::Invalid(
                "full_duplex.barge_in_ms must be positive when barge-in is enabled".to_string(),
            ));
        }
        if self.audio.playback_volume < 0.0 {
            return Err(ConfigError::Invalid(
                "audio.playback_volume must be non-negative".to_string(),
            ));
        }
        Ok(())
    }

    #[cfg(test)]
    pub fn build_providers(&self) -> Result<Providers, ConfigError> {
        self.build_providers_with_mock(false)
    }

    pub fn build_providers_with_mock(&self, mock: bool) -> Result<Providers, ConfigError> {
        if mock {
            let canned = match &self.llm {
                LlmConfig::Mock { canned_reply } => canned_reply
                    .clone()
                    .unwrap_or_else(|| "This is a mock front-desk reply.".to_string()),
                _ => "This is a mock front-desk reply.".to_string(),
            };
            return Ok(Providers {
                stt: Box::new(MockStt::new("I would like to book an appointment.")),
                llm: Box::new(MockLlm::new(canned)),
                tts: Box::new(MockTts::new()),
            });
        }

        let stt: Box<dyn Stt> = match &self.stt {
            SttConfig::Mock => Box::new(MockStt::new("I would like to book an appointment.")),
            SttConfig::OpenAiCompatible {
                base_url,
                api_key,
                model,
                language,
                prompt,
                timeout_secs,
            } => {
                let mut config = OpenAiSttConfig::new(base_url.clone(), model.clone());
                config.api_key = resolve_api_key(api_key)?;
                config.language = language.clone();
                config.prompt = prompt.clone();
                config.timeout = Duration::from_secs(*timeout_secs);
                Box::new(
                    OpenAiStt::new(config)
                        .map_err(|error| ConfigError::Provider(error.to_string()))?,
                )
            }
            SttConfig::WhisperCpp {
                base_url,
                language,
                timeout_secs,
            } => {
                let mut config = WhisperCppConfig::new(base_url.clone());
                config.language = language.clone();
                config.timeout = Duration::from_secs(*timeout_secs);
                Box::new(
                    WhisperCppStt::new(config)
                        .map_err(|error| ConfigError::Provider(error.to_string()))?,
                )
            }
        };

        let llm: Box<dyn Llm> = match &self.llm {
            LlmConfig::Mock { canned_reply } => {
                Box::new(MockLlm::new(canned_reply.clone().unwrap_or_else(|| {
                    "This is a mock front-desk reply.".to_string()
                })))
            }
            LlmConfig::OpenAiCompatible {
                base_url,
                api_key,
                model,
                timeout_secs,
            } => {
                let mut config = OpenAiLlmConfig::new(base_url.clone(), model.clone());
                config.api_key = resolve_api_key(api_key)?;
                config.timeout = Duration::from_secs(*timeout_secs);
                Box::new(
                    OpenAiLlm::new(config)
                        .map_err(|error| ConfigError::Provider(error.to_string()))?,
                )
            }
        };

        let tts: Box<dyn Tts> = match &self.tts {
            TtsConfig::Mock => Box::new(MockTts::new()),
            TtsConfig::OpenAiCompatible {
                base_url,
                api_key,
                model,
                voice,
                timeout_secs,
            } => {
                let mut config =
                    OpenAiTtsConfig::new(base_url.clone(), model.clone(), voice.clone());
                config.api_key = resolve_api_key(api_key)?;
                config.timeout = Duration::from_secs(*timeout_secs);
                Box::new(
                    OpenAiTts::new(config)
                        .map_err(|error| ConfigError::Provider(error.to_string()))?,
                )
            }
            TtsConfig::Command {
                program,
                args,
                feed_stdin,
                timeout_secs,
            } => {
                let mut config = CommandTtsConfig::new(program.clone());
                config.args = args.clone();
                config.feed_stdin = *feed_stdin;
                config.timeout = Duration::from_secs(*timeout_secs);
                Box::new(
                    CommandTts::new(config)
                        .map_err(|error| ConfigError::Provider(error.to_string()))?,
                )
            }
        };

        Ok(Providers { stt, llm, tts })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("failed to read config file: {0}")]
    Io(#[from] std::io::Error),
    #[error("failed to parse config file: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("invalid configuration: {0}")]
    Invalid(String),
    #[error("failed to construct provider: {0}")]
    Provider(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"
[agent]
system_prompt = "You are a front desk."

[stt]
provider = "mock"

[llm]
provider = "mock"

[tts]
provider = "mock"
"#;

    #[test]
    fn parses_minimal_config_with_defaults() {
        let config = RunConfig::from_toml_str(CONFIG).unwrap();
        assert_eq!(config.audio.sample_rate, 16_000);
        assert_eq!(config.full_duplex.barge_in_ms, 500);
        config.build_providers().unwrap();
    }

    #[test]
    fn rejects_empty_prompt() {
        let raw = CONFIG.replace("You are a front desk.", "");
        assert!(RunConfig::from_toml_str(&raw).is_err());
    }

    #[test]
    fn mock_override_builds_all_mocks() {
        let config = RunConfig::from_toml_str(CONFIG).unwrap();
        config.build_providers_with_mock(true).unwrap();
    }

    #[test]
    fn builds_hosted_openai_providers_with_literal_key() {
        let raw = r#"
[agent]
system_prompt = "You are a front desk."

[stt]
provider = "openai_compatible"
base_url = "https://api.openai.com/v1"
api_key = "sk-test"
model = "gpt-4o-transcribe"
language = "en"
prompt = "Front-desk vocabulary."

[llm]
provider = "openai_compatible"
base_url = "https://api.openai.com/v1"
api_key = "sk-test"
model = "gpt-4o"

[tts]
provider = "openai_compatible"
base_url = "https://api.openai.com/v1"
api_key = "sk-test"
model = "gpt-4o-mini-tts"
voice = "marin"
"#;
        let config = RunConfig::from_toml_str(raw).unwrap();
        config.build_providers().unwrap();
    }

    #[test]
    fn missing_api_key_environment_variable_is_reported() {
        let raw = r#"
[agent]
system_prompt = "You are a front desk."

[stt]
provider = "openai_compatible"
base_url = "https://api.openai.com/v1"
api_key = "${DANPHE_TEST_MISSING_KEY}"
model = "gpt-4o-transcribe"

[llm]
provider = "mock"

[tts]
provider = "mock"
"#;
        let config = RunConfig::from_toml_str(raw).unwrap();
        let error = match config.build_providers() {
            Ok(_) => panic!("expected a missing environment variable error"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("DANPHE_TEST_MISSING_KEY"));
    }

    #[test]
    fn resolves_api_key_literals_and_environment_references() {
        assert_eq!(resolve_api_key("  sk-literal  ").unwrap(), "sk-literal");
        assert_eq!(
            resolve_api_key("${PATH}").unwrap(),
            std::env::var("PATH").unwrap()
        );
    }
}
