//! Earwig engine: platform-agnostic capture → mix → encode pipeline.
//!
//! The engine knows nothing about Tauri or WASAPI. A platform backend
//! (see [`backend::Backend`]) opens capture streams that push packets into a
//! [`source::SourceSink`]; the [`mixer`] pulls fixed 10 ms blocks on a single
//! master timeline, aligning each source by its capture timestamps.

pub mod backend;
pub mod backup;
pub mod encoder;
pub mod meters;
pub mod mixer;
pub mod naming;
pub mod recovery;
pub mod session;
pub mod source;
pub mod state;

/// Output sample rate of the master timeline.
pub const OUTPUT_RATE: u32 = 48_000;
/// Frames per mixer block (10 ms).
pub const BLOCK_FRAMES: usize = (OUTPUT_RATE / 100) as usize;
/// Clock ticks per second. All timestamps are in 100 ns units.
pub const TICKS_PER_SEC: i64 = 10_000_000;

pub use backend::{Backend, PendingCapture, RunningStream, DeviceEvent, DeviceInfo, DeviceKind, StreamFormat};

pub use session::{Recorder, Session, SessionConfig, SessionStatus, SourceStatus, TakeInfo};
pub use state::{EngineState, OutputMode};
