//! Turn identity and lifecycle types shared by the controller and providers.

use std::fmt;

/// Monotonic identifier for one user turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TurnId(u64);

impl TurnId {
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for TurnId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "turn-{}", self.0)
    }
}

/// Allocates monotonically increasing turn identifiers.
#[derive(Debug, Clone, Default)]
pub struct TurnClock {
    next: u64,
}

impl TurnClock {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn issue(&mut self) -> TurnId {
        self.next += 1;
        TurnId::new(self.next)
    }

    pub fn current(&self) -> TurnId {
        TurnId::new(self.next)
    }
}

/// Coarse stage of a turn, used for logs and UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnStage {
    Transcribing,
    Thinking,
    Synthesizing,
    Playing,
    Done,
    Cancelled,
    Failed,
}

impl TurnStage {
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Cancelled | Self::Failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_increments() {
        let mut clock = TurnClock::new();
        let first = clock.issue();
        let second = clock.issue();
        assert_eq!(first.get(), 1);
        assert_eq!(second.get(), 2);
        assert!(second > first);
    }

    #[test]
    fn terminal_stages() {
        assert!(TurnStage::Done.is_terminal());
        assert!(!TurnStage::Thinking.is_terminal());
    }
}
