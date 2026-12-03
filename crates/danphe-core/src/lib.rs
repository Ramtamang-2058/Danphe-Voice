//! Core real-time primitives for Danphe Voice.
//!
//! This crate contains no network or device I/O. It owns audio types, DSP,
//! voice activity detection, and the full-duplex barge-in policy so that the
//! behaviour can be tested deterministically.

pub mod audio;
pub mod cancel;
pub mod controller;
pub mod denoise;
pub mod echo;
pub mod turn;
pub mod vad;

pub use audio::{
    AudioBuffer, AudioFormat, LinearResampler, PIPELINE_SAMPLE_RATE, downmix_to_mono, linear_to_db,
    peak, rms, rms_dbfs,
};
pub use cancel::{CancelToken, Cancelled};
pub use controller::{
    AgentActivity, BargeInDecision, FullDuplexConfig, FullDuplexController, InterruptReason,
};
pub use denoise::{Denoiser, NoiseGate, NoiseGateConfig};
pub use echo::{EchoCanceller, NlmsConfig, NlmsEchoCanceller};
pub use turn::{TurnClock, TurnId, TurnStage};
pub use vad::{EnergyVad, VadConfig, VadEvent, VoiceActivityDetector};
