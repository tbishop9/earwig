//! Lock-free hand-off from a capture thread to the mixer.
//!
//! The capture thread owns a [`SourceSink`]; the mixer owns the matching
//! [`SourceFeed`]. Samples travel as interleaved stereo `f32` at the device's
//! native rate. Alongside the samples the sink publishes [`Marker`]s mapping
//! a frame index to the capture timestamp, which the mixer uses to keep the
//! source on the master timeline.
//!
//! Real-time rules: nothing in the sink allocates, locks or logs.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::Arc;

use crate::TICKS_PER_SEC;

/// Frame `index` (in this source's stream) was captured at `time` (100 ns ticks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Marker {
    pub index: u64,
    pub time: i64,
}

/// State shared between capture thread, mixer and session supervisor.
#[derive(Debug, Default)]
pub struct SourceShared {
    /// Device went away (unplugged, disabled, invalidated).
    pub lost: AtomicBool,
    /// Time of the most recent packet.
    pub last_packet: AtomicI64,
    /// Frames dropped because the ring was full (mixer stalled).
    pub overflow_frames: AtomicU64,
    /// Frames of silence inserted for timestamp gaps / discontinuities.
    pub gap_frames: AtomicU64,
    /// Number of discontinuity flags seen.
    pub discontinuities: AtomicU64,
}

/// Gaps larger than this between expected and actual packet time are filled
/// with silence by the capture side.
const GAP_THRESHOLD: i64 = TICKS_PER_SEC / 50; // 20 ms

pub struct SourceSink {
    rate: u32,
    samples: rtrb::Producer<f32>,
    markers: rtrb::Producer<Marker>,
    pushed: u64,
    base: Option<Marker>,
    shared: Arc<SourceShared>,
}

pub struct SourceFeed {
    pub rate: u32,
    pub samples: rtrb::Consumer<f32>,
    pub markers: rtrb::Consumer<Marker>,
    pub shared: Arc<SourceShared>,
}

/// Create a sink/feed pair for a source at `rate` Hz with `seconds` of buffering.
pub fn channel(rate: u32, seconds: u32) -> (SourceSink, SourceFeed) {
    let cap = (rate as usize) * 2 * seconds as usize;
    let (sp, sc) = rtrb::RingBuffer::new(cap);
    let (mp, mc) = rtrb::RingBuffer::new(4096);
    let shared = Arc::new(SourceShared::default());
    (
        SourceSink { rate, samples: sp, markers: mp, pushed: 0, base: None, shared: shared.clone() },
        SourceFeed { rate, samples: sc, markers: mc, shared },
    )
}

impl SourceSink {
    pub fn rate(&self) -> u32 {
        self.rate
    }

    pub fn shared(&self) -> &Arc<SourceShared> {
        &self.shared
    }

    pub fn mark_lost(&self) {
        self.shared.lost.store(true, Ordering::Release);
    }

    /// Push one captured packet.
    ///
    /// * `frames` – number of frames in the packet.
    /// * `time` – capture time of the first frame (100 ns ticks), if known.
    /// * `discontinuity` – the device reported a glitch before this packet.
    /// * `frame` – returns the stereo sample pair for frame `i`; not called
    ///   when `silent` is true.
    #[inline]
    pub fn write_packet<F>(&mut self, frames: usize, time: Option<i64>, discontinuity: bool, silent: bool, mut frame: F)
    where
        F: FnMut(usize) -> (f32, f32),
    {
        if discontinuity {
            self.shared.discontinuities.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(t) = time {
            self.shared.last_packet.store(t, Ordering::Relaxed);
            match self.base {
                None => self.base = Some(Marker { index: self.pushed, time: t }),
                Some(b) => {
                    let expected = b.time + ((self.pushed - b.index) as i128 * TICKS_PER_SEC as i128 / self.rate as i128) as i64;
                    let gap = t - expected;
                    if gap > GAP_THRESHOLD {
                        // Device skipped time: keep the stream continuous with silence.
                        let fill = (gap as i128 * self.rate as i128 / TICKS_PER_SEC as i128) as usize;
                        let written = self.push_silence(fill);
                        self.shared.gap_frames.fetch_add(written as u64, Ordering::Relaxed);
                        self.base = Some(Marker { index: self.pushed, time: t });
                    } else if gap < -GAP_THRESHOLD || discontinuity {
                        // Clock jumped backwards or glitch: re-anchor.
                        self.base = Some(Marker { index: self.pushed, time: t });
                    }
                }
            }
            let _ = self.markers.push(Marker { index: self.pushed, time: t });
        }

        if silent {
            self.push_silence(frames);
            return;
        }
        let room = self.samples.slots() / 2;
        let n = frames.min(room);
        if let Ok(mut chunk) = self.samples.write_chunk_uninit(n * 2) {
            let (a, b) = chunk.as_mut_slices();
            let mut right = 0.0f32;
            for (i, slot) in a.iter_mut().chain(b.iter_mut()).enumerate() {
                if i % 2 == 0 {
                    let (l, r) = frame(i / 2);
                    right = r;
                    slot.write(l);
                } else {
                    slot.write(right);
                }
            }
            // SAFETY: all n*2 slots were initialised above.
            unsafe { chunk.commit_all() };
        }
        self.pushed += n as u64;
        if n < frames {
            self.shared.overflow_frames.fetch_add((frames - n) as u64, Ordering::Relaxed);
        }
    }

    fn push_silence(&mut self, frames: usize) -> usize {
        let n = frames.min(self.samples.slots() / 2);
        if let Ok(mut chunk) = self.samples.write_chunk_uninit(n * 2) {
            let (a, b) = chunk.as_mut_slices();
            for slot in a.iter_mut().chain(b.iter_mut()) {
                slot.write(0.0);
            }
            unsafe { chunk.commit_all() };
        }
        self.pushed += n as u64;
        if n < frames {
            self.shared.overflow_frames.fetch_add((frames - n) as u64, Ordering::Relaxed);
        }
        n
    }
}

/// Downmix an arbitrary channel layout (WAVEFORMATEXTENSIBLE order:
/// FL FR FC LFE BL BR ...) to stereo.
#[inline]
pub fn downmix(samples: &[f32]) -> (f32, f32) {
    match samples.len() {
        0 => (0.0, 0.0),
        1 => (samples[0], samples[0]),
        2 => (samples[0], samples[1]),
        n => {
            const C: f32 = std::f32::consts::FRAC_1_SQRT_2;
            let fc = samples[2] * C;
            let (mut l, mut r) = (samples[0] + fc, samples[1] + fc);
            if n >= 6 {
                l += samples[4] * C;
                r += samples[5] * C;
            }
            (l * 0.6, r * 0.6)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_marks() {
        let (mut sink, mut feed) = channel(48_000, 1);
        sink.write_packet(480, Some(0), false, false, |i| (i as f32, -(i as f32)));
        assert_eq!(feed.samples.slots(), 960);
        assert_eq!(feed.markers.pop().unwrap(), Marker { index: 0, time: 0 });
        assert_eq!(feed.samples.pop().unwrap(), 0.0);
        feed.samples.pop().unwrap();
        assert_eq!(feed.samples.pop().unwrap(), 1.0);
        assert_eq!(feed.samples.pop().unwrap(), -1.0);
    }

    #[test]
    fn fills_timestamp_gaps_with_silence() {
        let (mut sink, mut feed) = channel(48_000, 2);
        sink.write_packet(480, Some(0), false, false, |_| (1.0, 1.0));
        // Next packet arrives 110 ms later instead of 10 ms: 100 ms gap.
        sink.write_packet(480, Some(1_100_000), false, false, |_| (1.0, 1.0));
        assert_eq!(feed.samples.slots() / 2, 480 + 4800 + 480);
        feed.markers.pop().unwrap();
        assert_eq!(feed.markers.pop().unwrap(), Marker { index: 5280, time: 1_100_000 });
    }

    #[test]
    fn small_jitter_is_not_filled() {
        let (mut sink, feed) = channel(48_000, 1);
        sink.write_packet(480, Some(0), false, false, |_| (1.0, 1.0));
        sink.write_packet(480, Some(105_000), false, false, |_| (1.0, 1.0));
        assert_eq!(feed.samples.slots() / 2, 960);
    }

    #[test]
    fn overflow_is_counted_not_blocking() {
        let (mut sink, _feed) = channel(1000, 1);
        sink.write_packet(1500, Some(0), false, false, |_| (0.5, 0.5));
        assert_eq!(sink.shared().overflow_frames.load(Ordering::Relaxed), 500);
    }
}
