//! Core real-time primitives for Danphe Voice.
//!
//! This crate contains no network or device I/O. It owns audio types, DSP,
//! voice activity detection, and the full-duplex barge-in policy so that the
//! behaviour can be tested deterministically.

/// Sample rate used by the internal speech pipeline.
pub const PIPELINE_SAMPLE_RATE: u32 = 16_000;
