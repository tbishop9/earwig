//! Traits a platform audio backend implements. The engine drives these;
//! `earwig-wasapi` implements them for Windows.

use serde::{Deserialize, Serialize};

use crate::source::SourceSink;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceKind {
    /// A microphone / capture endpoint.
    Capture,
    /// A playback endpoint; capturing from it means loopback.
    Render,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub kind: DeviceKind,
    pub is_default: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamFormat {
    pub rate: u32,
    pub channels: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum DeviceEvent {
    Added { id: String },
    Removed { id: String },
    StateChanged { id: String },
    DefaultChanged { kind: DeviceKind, id: Option<String> },
}

/// A capture stream that has been opened (format known) but not started.
pub trait PendingCapture: Send {
    fn format(&self) -> StreamFormat;
    /// Start delivering packets into `sink` on a dedicated real-time thread.
    fn start(self: Box<Self>, sink: SourceSink) -> anyhow::Result<Box<dyn RunningStream>>;
}

/// A running stream. Dropping it must stop the stream and join its thread.
pub trait RunningStream: Send {
    fn stop(&mut self);
}

pub type DeviceCallback = Box<dyn Fn(DeviceEvent) + Send + Sync>;

pub trait Backend: Send + Sync + 'static {
    fn devices(&self) -> anyhow::Result<Vec<DeviceInfo>>;
    fn default_device(&self, kind: DeviceKind) -> anyhow::Result<Option<String>>;
    /// Monotonic clock in 100 ns ticks, same timebase as packet timestamps.
    fn now(&self) -> i64;
    /// Open a mic (`Capture`) or a loopback of a playback device (`Render`).
    fn open_capture(&self, kind: DeviceKind, device_id: &str) -> anyhow::Result<Box<dyn PendingCapture>>;
    /// Play silence on a render device so loopback keeps producing packets.
    fn open_keepalive(&self, device_id: &str) -> anyhow::Result<Box<dyn RunningStream>>;
    /// Watch for device add/remove/default changes. Dropping the returned
    /// guard unregisters.
    fn watch(&self, callback: DeviceCallback) -> anyhow::Result<Box<dyn Send>>;
}
