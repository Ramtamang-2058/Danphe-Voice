//! Turn pipeline: STT -> LLM -> TTS, with cooperative cancellation.

use std::sync::Arc;

use crossbeam_channel::Sender;
use danphe_core::{AudioBuffer, CancelToken, Cancelled, TurnId, TurnStage};
use danphe_providers::{ChatMessage, ChatRequest, Llm, LlmError, Stt, SttError, Tts, TtsError};

use crate::config::Providers;

/// Runtime prompt and sampling settings.
#[derive(Debug, Clone)]
pub struct ConversationConfig {
    pub system_prompt: String,
    pub temperature: f32,
    pub max_tokens: u32,
    pub max_history_messages: usize,
}

/// Everything produced by one successful turn.
#[derive(Debug, Clone, PartialEq)]
pub struct TurnResult {
    pub transcript: String,
    pub reply: String,
    pub audio: AudioBuffer,
}

/// Progressive turn notifications.
pub trait TurnObserver {
    fn stage(&mut self, _stage: TurnStage) {}
    fn transcript(&mut self, _text: &str) {}
    fn reply(&mut self, _text: &str) {}
}

impl TurnObserver for () {}

/// Provider ports used for one turn.
pub struct Pipeline<'a> {
    pub stt: &'a dyn Stt,
    pub llm: &'a dyn Llm,
    pub tts: &'a dyn Tts,
}

/// One turn event delivered to the runtime loop.
#[derive(Debug, Clone)]
pub enum TurnEvent {
    Stage {
        turn: TurnId,
        stage: TurnStage,
    },
    Transcript {
        turn: TurnId,
        text: String,
    },
    Reply {
        turn: TurnId,
        text: String,
    },
    Audio {
        turn: TurnId,
        transcript: String,
        reply: String,
        audio: AudioBuffer,
    },
    NoSpeech {
        turn: TurnId,
    },
    Cancelled {
        turn: TurnId,
    },
    Failed {
        turn: TurnId,
        error: String,
    },
}

impl TurnEvent {
    pub const fn turn(&self) -> TurnId {
        match self {
            Self::Stage { turn, .. }
            | Self::Transcript { turn, .. }
            | Self::Reply { turn, .. }
            | Self::Audio { turn, .. }
            | Self::NoSpeech { turn }
            | Self::Cancelled { turn }
            | Self::Failed { turn, .. } => *turn,
        }
    }
}

/// Errors produced while running a turn.
#[derive(Debug, thiserror::Error)]
pub enum TurnError {
    #[error("turn cancelled")]
    Cancelled,
    #[error("no speech recognized")]
    NoSpeech,
    #[error("language model returned an empty reply")]
    EmptyReply,
    #[error("speech-to-text failed: {0}")]
    Stt(#[from] SttError),
    #[error("language model failed: {0}")]
    Llm(#[from] LlmError),
    #[error("text-to-speech failed: {0}")]
    Tts(#[from] TtsError),
}

impl From<Cancelled> for TurnError {
    fn from(_: Cancelled) -> Self {
        Self::Cancelled
    }
}

/// Run one turn synchronously. Used by the worker and by the selftest.
pub fn execute_turn(
    pipeline: Pipeline<'_>,
    audio: &AudioBuffer,
    history: &[ChatMessage],
    config: &ConversationConfig,
    cancel: &CancelToken,
    observer: &mut dyn TurnObserver,
) -> Result<TurnResult, TurnError> {
    cancel.check()?;

    observer.stage(TurnStage::Transcribing);
    let transcript = match pipeline.stt.transcribe(audio, cancel) {
        Ok(transcript) => transcript,
        Err(SttError::Cancelled) => return Err(TurnError::Cancelled),
        Err(error) => return Err(TurnError::Stt(error)),
    };
    if transcript.is_empty() {
        return Err(TurnError::NoSpeech);
    }
    cancel.check()?;
    observer.transcript(&transcript.text);

    observer.stage(TurnStage::Thinking);
    let mut messages = Vec::with_capacity(history.len() + 2);
    messages.push(ChatMessage::system(config.system_prompt.clone()));
    let keep = history.len().min(config.max_history_messages);
    messages.extend(
        history[history.len().saturating_sub(keep)..]
            .iter()
            .cloned(),
    );
    messages.push(ChatMessage::user(transcript.text.clone()));
    let request = ChatRequest::new(messages).with_sampling(config.temperature, config.max_tokens);

    let reply = match pipeline.llm.complete(&request, cancel) {
        Ok(response) => response.text.trim().to_string(),
        Err(LlmError::Cancelled) => return Err(TurnError::Cancelled),
        Err(error) => return Err(TurnError::Llm(error)),
    };
    if reply.is_empty() {
        return Err(TurnError::EmptyReply);
    }
    cancel.check()?;
    observer.reply(&reply);

    observer.stage(TurnStage::Synthesizing);
    let audio = match pipeline.tts.synthesize(&reply, cancel) {
        Ok(audio) => audio,
        Err(TtsError::Cancelled) => return Err(TurnError::Cancelled),
        Err(error) => return Err(TurnError::Tts(error)),
    };
    cancel.check()?;

    Ok(TurnResult {
        transcript: transcript.text,
        reply,
        audio,
    })
}

/// Owns providers and spawns one worker per turn.
pub struct ConversationEngine {
    stt: Arc<dyn Stt>,
    llm: Arc<dyn Llm>,
    tts: Arc<dyn Tts>,
    config: ConversationConfig,
}

impl ConversationEngine {
    pub fn new(providers: Providers, config: ConversationConfig) -> Self {
        Self {
            stt: providers.stt.into(),
            llm: providers.llm.into(),
            tts: providers.tts.into(),
            config,
        }
    }

    /// Start a turn on a worker thread. Events are best-effort.
    pub fn start_turn(
        &self,
        turn: TurnId,
        audio: AudioBuffer,
        history: Vec<ChatMessage>,
        cancel: CancelToken,
        events: Sender<TurnEvent>,
    ) {
        let stt = self.stt.clone();
        let llm = self.llm.clone();
        let tts = self.tts.clone();
        let config = self.config.clone();

        std::thread::spawn(move || {
            let mut observer = EventObserver {
                turn,
                events: events.clone(),
            };
            let outcome = execute_turn(
                Pipeline {
                    stt: &*stt,
                    llm: &*llm,
                    tts: &*tts,
                },
                &audio,
                &history,
                &config,
                &cancel,
                &mut observer,
            );
            let event = match outcome {
                Ok(result) => TurnEvent::Audio {
                    turn,
                    transcript: result.transcript,
                    reply: result.reply,
                    audio: result.audio,
                },
                Err(TurnError::Cancelled) => TurnEvent::Cancelled { turn },
                Err(TurnError::NoSpeech) => TurnEvent::NoSpeech { turn },
                Err(error) => TurnEvent::Failed {
                    turn,
                    error: error.to_string(),
                },
            };
            let _ = events.send(event);
        });
    }
}

struct EventObserver {
    turn: TurnId,
    events: Sender<TurnEvent>,
}

impl TurnObserver for EventObserver {
    fn stage(&mut self, stage: TurnStage) {
        let _ = self.events.send(TurnEvent::Stage {
            turn: self.turn,
            stage,
        });
    }

    fn transcript(&mut self, text: &str) {
        let _ = self.events.send(TurnEvent::Transcript {
            turn: self.turn,
            text: text.to_string(),
        });
    }

    fn reply(&mut self, text: &str) {
        let _ = self.events.send(TurnEvent::Reply {
            turn: self.turn,
            text: text.to_string(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use danphe_providers::{MockLlm, MockStt, MockTts};
    use std::time::Duration;

    fn config() -> ConversationConfig {
        ConversationConfig {
            system_prompt: "You are a front desk.".to_string(),
            temperature: 0.0,
            max_tokens: 32,
            max_history_messages: 10,
        }
    }

    fn audio() -> AudioBuffer {
        AudioBuffer::new(16_000, vec![0.0; 3_200])
    }

    #[test]
    fn runs_pipeline_and_observes_stages() {
        #[derive(Default)]
        struct Recorder {
            stages: Vec<TurnStage>,
            transcript: String,
            reply: String,
        }
        impl TurnObserver for Recorder {
            fn stage(&mut self, stage: TurnStage) {
                self.stages.push(stage);
            }
            fn transcript(&mut self, text: &str) {
                self.transcript = text.to_string();
            }
            fn reply(&mut self, text: &str) {
                self.reply = text.to_string();
            }
        }

        let stt = MockStt::scripted(["Book me for Tuesday."]);
        let llm = MockLlm::scripted(["Tuesday at 10 works."]);
        let tts = MockTts::new();
        let cancel = CancelToken::new();
        let mut recorder = Recorder::default();
        let result = execute_turn(
            Pipeline {
                stt: &stt,
                llm: &llm,
                tts: &tts,
            },
            &audio(),
            &[],
            &config(),
            &cancel,
            &mut recorder,
        )
        .unwrap();

        assert_eq!(result.transcript, "Book me for Tuesday.");
        assert_eq!(result.reply, "Tuesday at 10 works.");
        assert!(!result.audio.is_empty());
        assert_eq!(
            recorder.stages,
            vec![
                TurnStage::Transcribing,
                TurnStage::Thinking,
                TurnStage::Synthesizing
            ]
        );
        assert_eq!(recorder.transcript, result.transcript);
        assert_eq!(recorder.reply, result.reply);
    }

    #[test]
    fn cancelled_turn_stops_before_stt() {
        let stt = MockStt::scripted(["never used"]);
        let llm = MockLlm::scripted(["never used"]);
        let tts = MockTts::new();
        let cancel = CancelToken::new();
        cancel.cancel();
        let error = execute_turn(
            Pipeline {
                stt: &stt,
                llm: &llm,
                tts: &tts,
            },
            &audio(),
            &[],
            &config(),
            &cancel,
            &mut (),
        )
        .unwrap_err();
        assert!(matches!(error, TurnError::Cancelled));
    }

    #[test]
    fn empty_transcript_is_reported() {
        let stt = MockStt::new("");
        let llm = MockLlm::scripted(["unused"]);
        let tts = MockTts::new();
        let cancel = CancelToken::new();
        let error = execute_turn(
            Pipeline {
                stt: &stt,
                llm: &llm,
                tts: &tts,
            },
            &audio(),
            &[],
            &config(),
            &cancel,
            &mut (),
        )
        .unwrap_err();
        assert!(matches!(error, TurnError::NoSpeech));
    }

    #[test]
    fn worker_emits_audio_event() {
        let engine = ConversationEngine::new(
            Providers {
                stt: Box::new(MockStt::scripted(["Hello"])),
                llm: Box::new(MockLlm::scripted(["Hi there."])),
                tts: Box::new(MockTts::new()),
            },
            config(),
        );
        let (sender, receiver) = crossbeam_channel::unbounded();
        engine.start_turn(
            TurnId::new(1),
            audio(),
            Vec::new(),
            CancelToken::new(),
            sender,
        );
        let event = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(matches!(event, TurnEvent::Stage { .. }));
        let event = loop {
            let event = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
            if matches!(event, TurnEvent::Audio { .. }) {
                break event;
            }
        };
        if let TurnEvent::Audio {
            transcript, reply, ..
        } = event
        {
            assert_eq!(transcript, "Hello");
            assert_eq!(reply, "Hi there.");
        }
    }
}
