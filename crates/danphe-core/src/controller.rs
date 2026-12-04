//! Full-duplex barge-in policy.
//!
//! The controller is deliberately independent of audio I/O and providers. It
//! consumes VAD events and turn lifecycle callbacks, and returns a decision:
//! keep going, treat the overlap as a backchannel, or interrupt the agent.
//! This keeps the hardest conversational rule deterministic and testable.

use crate::turn::TurnId;
use crate::vad::VadEvent;

/// Policy knobs for overlap handling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FullDuplexConfig {
    /// When disabled, user speech never interrupts the agent.
    pub enabled: bool,
    /// Sustained user speech at or above this duration interrupts the agent.
    pub barge_in_ms: u32,
    /// User speech at or below this duration is treated as a backchannel.
    pub backchannel_max_ms: u32,
    /// A partial transcript with at least this many words interrupts the agent.
    pub barge_in_words: usize,
    /// If user speech starts this soon after agent speech, yield immediately.
    pub double_start_window_ms: u32,
    /// Allow user speech to cancel a turn before the agent has started speaking.
    ///
    /// Keeping this off means a slow provider cannot be interrupted into
    /// silence: the reply reaches playback, and the user can barge in then.
    pub barge_in_during_thinking: bool,
}

impl Default for FullDuplexConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            barge_in_ms: 500,
            backchannel_max_ms: 250,
            barge_in_words: 2,
            double_start_window_ms: 200,
            barge_in_during_thinking: true,
        }
    }
}

/// What the agent is currently doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentActivity {
    Idle,
    Thinking { turn: TurnId, started_ms: u64 },
    Speaking { turn: TurnId, started_ms: u64 },
}

impl AgentActivity {
    pub const fn turn(self) -> Option<TurnId> {
        match self {
            Self::Idle => None,
            Self::Thinking { turn, .. } | Self::Speaking { turn, .. } => Some(turn),
        }
    }

    pub const fn started_ms(self) -> Option<u64> {
        match self {
            Self::Idle => None,
            Self::Thinking { started_ms, .. } | Self::Speaking { started_ms, .. } => {
                Some(started_ms)
            }
        }
    }

    pub const fn is_active(self) -> bool {
        !matches!(self, Self::Idle)
    }
}

/// Why the controller decided to interrupt the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterruptReason {
    /// The user spoke for at least `barge_in_ms`.
    SustainedSpeech,
    /// A partial transcript contained at least `barge_in_words` words.
    Words,
    /// The user and the agent started speaking at almost the same time.
    SimultaneousStart,
}

/// Controller decision for one observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BargeInDecision {
    /// Continue as before.
    None,
    /// A short acknowledgement; keep speaking (optionally duck).
    Backchannel { turn: TurnId, duration_ms: u32 },
    /// Cancel the active turn and listen.
    Interrupt {
        turn: TurnId,
        reason: InterruptReason,
    },
}

impl BargeInDecision {
    pub const fn is_interrupt(self) -> bool {
        matches!(self, Self::Interrupt { .. })
    }
}

#[derive(Debug, Clone, Copy)]
struct ActiveAgent {
    turn: TurnId,
    started_ms: u64,
}

/// Deterministic full-duplex policy engine.
#[derive(Debug, Clone)]
pub struct FullDuplexController {
    config: FullDuplexConfig,
    activity: AgentActivity,
    user_speaking: bool,
    speech_started_ms: Option<u64>,
}

impl FullDuplexController {
    pub fn new(config: FullDuplexConfig) -> Self {
        assert!(config.barge_in_ms > 0, "barge-in duration must be positive");
        assert!(
            config.barge_in_words > 0,
            "barge-in word count must be positive"
        );
        Self {
            config,
            activity: AgentActivity::Idle,
            user_speaking: false,
            speech_started_ms: None,
        }
    }

    pub fn config(&self) -> FullDuplexConfig {
        self.config
    }

    pub fn activity(&self) -> AgentActivity {
        self.activity
    }

    pub fn is_agent_active(&self) -> bool {
        self.activity.is_active()
    }

    pub fn is_user_speaking(&self) -> bool {
        self.user_speaking
    }

    /// The agent has accepted a turn and is transcribing/thinking.
    pub fn on_thinking_started(&mut self, turn: TurnId, now_ms: u64) {
        self.activity = AgentActivity::Thinking {
            turn,
            started_ms: now_ms,
        };
    }

    /// The agent has started playing the reply for a turn.
    pub fn on_playback_started(&mut self, turn: TurnId, now_ms: u64) {
        match self.activity {
            AgentActivity::Thinking { turn: current, .. } if current == turn => {
                self.activity = AgentActivity::Speaking {
                    turn,
                    started_ms: now_ms,
                };
            }
            AgentActivity::Idle => {
                self.activity = AgentActivity::Speaking {
                    turn,
                    started_ms: now_ms,
                };
            }
            _ => {}
        }
    }

    /// A turn finished normally. Stale callbacks are ignored.
    pub fn on_turn_finished(&mut self, turn: TurnId) {
        if self.activity.turn() == Some(turn) {
            self.activity = AgentActivity::Idle;
        }
    }

    /// The agent is idle and listening for a new utterance.
    pub fn on_listening(&mut self) {
        self.activity = AgentActivity::Idle;
    }

    /// Feed one VAD frame.
    pub fn on_vad(&mut self, event: &VadEvent, now_ms: u64) -> BargeInDecision {
        if !self.config.enabled {
            return BargeInDecision::None;
        }

        if event.onset {
            self.user_speaking = true;
            self.speech_started_ms = Some(now_ms);

            if let Some(active) = self.active_agent() {
                if self.can_interrupt()
                    && now_ms.saturating_sub(active.started_ms)
                        <= self.config.double_start_window_ms as u64
                {
                    return self.interrupt(active.turn, InterruptReason::SimultaneousStart);
                }
            }
            return BargeInDecision::None;
        }

        if event.offset {
            self.user_speaking = false;
            let duration_ms = self
                .speech_started_ms
                .take()
                .map(|start| now_ms.saturating_sub(start).min(u32::MAX as u64) as u32)
                .unwrap_or(0);

            if let Some(active) = self.active_agent() {
                if duration_ms > 0 && duration_ms <= self.config.backchannel_max_ms {
                    return BargeInDecision::Backchannel {
                        turn: active.turn,
                        duration_ms,
                    };
                }
            }
            return BargeInDecision::None;
        }

        if event.speech && self.user_speaking {
            if let Some(active) = self.active_agent() {
                let duration_ms = self
                    .speech_started_ms
                    .map(|start| now_ms.saturating_sub(start).min(u32::MAX as u64) as u32)
                    .unwrap_or(0);
                if self.can_interrupt() && duration_ms >= self.config.barge_in_ms {
                    return self.interrupt(active.turn, InterruptReason::SustainedSpeech);
                }
            }
        }

        BargeInDecision::None
    }

    /// Feed a partial STT transcript for the current utterance.
    pub fn on_partial_transcript(&mut self, text: &str) -> BargeInDecision {
        if !self.config.enabled {
            return BargeInDecision::None;
        }

        let words = text
            .split_whitespace()
            .filter(|word| word.chars().any(char::is_alphanumeric))
            .count();
        if words >= self.config.barge_in_words && self.can_interrupt() {
            if let Some(active) = self.active_agent() {
                return self.interrupt(active.turn, InterruptReason::Words);
            }
        }
        BargeInDecision::None
    }

    pub fn reset(&mut self) {
        self.activity = AgentActivity::Idle;
        self.user_speaking = false;
        self.speech_started_ms = None;
    }

    fn active_agent(&self) -> Option<ActiveAgent> {
        self.activity
            .turn()
            .zip(self.activity.started_ms())
            .map(|(turn, started_ms)| ActiveAgent { turn, started_ms })
    }

    fn can_interrupt(&self) -> bool {
        self.config.barge_in_during_thinking
            || !matches!(self.activity, AgentActivity::Thinking { .. })
    }

    fn interrupt(&mut self, turn: TurnId, reason: InterruptReason) -> BargeInDecision {
        self.activity = AgentActivity::Idle;
        BargeInDecision::Interrupt { turn, reason }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(value: u64) -> TurnId {
        TurnId::new(value)
    }

    fn onset() -> VadEvent {
        VadEvent {
            speech: true,
            onset: true,
            ..VadEvent::default()
        }
    }

    fn speech() -> VadEvent {
        VadEvent {
            speech: true,
            ..VadEvent::default()
        }
    }

    fn offset() -> VadEvent {
        VadEvent {
            speech: false,
            offset: true,
            ..VadEvent::default()
        }
    }

    #[test]
    fn idle_agent_never_barges_in() {
        let mut controller = FullDuplexController::new(FullDuplexConfig::default());
        assert_eq!(controller.on_vad(&onset(), 0), BargeInDecision::None);
        assert_eq!(controller.on_vad(&speech(), 2_000), BargeInDecision::None);
        assert_eq!(controller.on_vad(&offset(), 2_000), BargeInDecision::None);
    }

    #[test]
    fn short_backchannel_does_not_interrupt() {
        let mut controller = FullDuplexController::new(FullDuplexConfig::default());
        controller.on_playback_started(turn(1), 0);

        assert_eq!(controller.on_vad(&onset(), 1_000), BargeInDecision::None);
        assert_eq!(controller.on_vad(&speech(), 1_100), BargeInDecision::None);
        assert_eq!(controller.on_vad(&speech(), 1_200), BargeInDecision::None);
        assert_eq!(
            controller.on_vad(&offset(), 1_250),
            BargeInDecision::Backchannel {
                turn: turn(1),
                duration_ms: 250,
            }
        );
        assert_eq!(controller.activity().turn(), Some(turn(1)));
    }

    #[test]
    fn sustained_speech_interrupts_once() {
        let mut controller = FullDuplexController::new(FullDuplexConfig::default());
        controller.on_playback_started(turn(1), 0);

        assert_eq!(controller.on_vad(&onset(), 1_000), BargeInDecision::None);
        assert_eq!(controller.on_vad(&speech(), 1_250), BargeInDecision::None);
        assert_eq!(
            controller.on_vad(&speech(), 1_500),
            BargeInDecision::Interrupt {
                turn: turn(1),
                reason: InterruptReason::SustainedSpeech,
            }
        );
        assert!(!controller.is_agent_active());
        assert_eq!(controller.on_vad(&speech(), 1_600), BargeInDecision::None);
    }

    #[test]
    fn simultaneous_start_yields_immediately() {
        let mut controller = FullDuplexController::new(FullDuplexConfig::default());
        controller.on_thinking_started(turn(7), 1_000);

        assert_eq!(
            controller.on_vad(&onset(), 1_050),
            BargeInDecision::Interrupt {
                turn: turn(7),
                reason: InterruptReason::SimultaneousStart,
            }
        );
    }

    #[test]
    fn thinking_barge_in_can_be_disabled_until_playback() {
        let mut controller = FullDuplexController::new(FullDuplexConfig {
            barge_in_during_thinking: false,
            ..FullDuplexConfig::default()
        });
        controller.on_thinking_started(turn(1), 1_000);
        assert_eq!(controller.on_vad(&onset(), 1_050), BargeInDecision::None);
        assert_eq!(controller.on_vad(&speech(), 2_000), BargeInDecision::None);
        assert!(controller.is_agent_active());

        controller.on_playback_started(turn(1), 2_100);
        assert_eq!(
            controller.on_vad(&speech(), 2_600),
            BargeInDecision::Interrupt {
                turn: turn(1),
                reason: InterruptReason::SustainedSpeech,
            }
        );
    }

    #[test]
    fn partial_words_interrupt() {
        let mut controller = FullDuplexController::new(FullDuplexConfig::default());
        controller.on_playback_started(turn(3), 0);

        assert_eq!(
            controller.on_partial_transcript("mhm"),
            BargeInDecision::None
        );
        assert_eq!(
            controller.on_partial_transcript("I need an appointment"),
            BargeInDecision::Interrupt {
                turn: turn(3),
                reason: InterruptReason::Words,
            }
        );
    }

    #[test]
    fn stale_turn_callbacks_are_ignored() {
        let mut controller = FullDuplexController::new(FullDuplexConfig::default());
        controller.on_thinking_started(turn(1), 0);
        assert!(controller.on_vad(&onset(), 100).is_interrupt());

        controller.on_thinking_started(turn(2), 200);
        controller.on_turn_finished(turn(1));
        assert_eq!(controller.activity().turn(), Some(turn(2)));

        controller.on_turn_finished(turn(2));
        assert!(!controller.is_agent_active());
    }

    #[test]
    fn disabled_controller_is_inert() {
        let mut controller = FullDuplexController::new(FullDuplexConfig {
            enabled: false,
            ..FullDuplexConfig::default()
        });
        controller.on_playback_started(turn(1), 0);
        assert_eq!(controller.on_vad(&onset(), 1_000), BargeInDecision::None);
        assert_eq!(controller.on_vad(&speech(), 2_000), BargeInDecision::None);
        assert_eq!(
            controller.on_partial_transcript("please stop"),
            BargeInDecision::None
        );
    }
}
