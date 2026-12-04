//! WASAPI implementation of the Earwig engine's [`earwig_engine::Backend`].
//!
//! * Mic capture: shared-mode, event-driven.
//! * System audio: loopback capture on a render endpoint, plus a silent
//!   render "keep-alive" stream so loopback keeps delivering packets while
//!   nothing is playing.
//! * Every packet carries its QPC timestamp (100 ns units).
//! * Capture threads run at MMCSS "Pro Audio" priority and do nothing but
//!   convert samples into the lock-free ring.

#[cfg(windows)]
mod com;
#[cfg(windows)]
mod imp;
#[cfg(windows)]
mod notify;

#[cfg(windows)]
pub use imp::WasapiBackend;
