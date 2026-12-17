//! Audio playback for YouTube Music Native.
//!
//! [`Player`] runs a mixer thread that feeds the system's default output
//! device. Tracks are queued ahead of time, so consecutive songs play without
//! gaps or crossfade into each other.

mod decoder;
pub mod eq;
mod mixer;
mod player;

pub use decoder::Decoder;
pub use mixer::Mixer;
pub use player::{Player, PlayerState};

use std::path::PathBuf;
use std::sync::Arc;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("cannot open audio: {0}")]
    Open(String),
    #[error("cannot decode audio: {0}")]
    Decode(String),
    #[error("audio output: {0}")]
    Output(String),
}

pub type Result<T> = std::result::Result<T, Error>;

/// Encoded audio to play.
#[derive(Clone, Debug)]
pub enum Source {
    File(PathBuf),
    Memory(Arc<[u8]>),
    /// Read through readers the source hands out, such as a download that is
    /// still arriving. Reads may block until the bytes are there.
    Stream(Arc<dyn StreamSource>),
}

/// Anything the decoder can read from and seek in.
pub trait ReadSeek: std::io::Read + std::io::Seek + Send + Sync {}
impl<T: std::io::Read + std::io::Seek + Send + Sync> ReadSeek for T {}

/// Hands out readers over the same encoded audio.
pub trait StreamSource: Send + Sync + std::fmt::Debug {
    /// A new reader at the start.
    fn reader(&self) -> Box<dyn ReadSeek>;
    /// Total size in bytes, when known.
    fn byte_len(&self) -> Option<u64>;
    /// Whether every byte is there. Until then the decoder reads front to
    /// back, so it never waits on parts far ahead.
    fn is_complete(&self) -> bool;
    /// Whether the `len` bytes from `from` (or up to the end) are there, so
    /// reading them will not wait.
    fn has(&self, from: u64, len: u64) -> bool;
}

/// A track handed to the player.
#[derive(Clone, Debug)]
pub struct TrackRequest {
    /// Caller-chosen id, echoed in events.
    pub id: u64,
    pub source: Source,
    /// Loudness correction in dB, applied when normalization is on.
    pub gain_db: f32,
    /// Known length, used when the file does not state it.
    pub duration: Option<f64>,
    /// Start position in seconds.
    pub start_at: f64,
}

impl TrackRequest {
    pub fn new(id: u64, source: Source) -> Self {
        Self { id, source, gain_db: 0.0, duration: None, start_at: 0.0 }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Crossfade length in seconds; 0 plays tracks back to back without a gap.
    pub crossfade: f32,
    /// Apply each track's loudness correction.
    pub normalize: bool,
    pub eq_enabled: bool,
    /// Gains in dB for [`eq::BANDS`].
    pub eq_gains: [f32; 10],
    /// Fold stereo to mono.
    pub mono: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self { crossfade: 0.0, normalize: true, eq_enabled: false, eq_gains: [0.0; 10], mono: false }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// A new track became audible; `from` is the previous one.
    TrackChanged {
        from: Option<u64>,
        to: u64,
        duration: Option<f64>,
    },
    /// The last queued track finished and nothing follows.
    Ended {
        id: u64,
    },
    /// Periodic progress of the audible track.
    Position {
        id: u64,
        position: f64,
        duration: Option<f64>,
    },
    State(PlayerState),
    /// Playback waits for a download to catch up (`true`), or goes on again.
    Buffering(bool),
    Error {
        id: u64,
        message: String,
    },
    /// The output device opened (`device`) or could not be opened (`error`).
    Output {
        device: Option<String>,
        error: Option<String>,
    },
}
