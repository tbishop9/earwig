//! The mixer: one master timeline at [`OUTPUT_RATE`], rendered in fixed
//! [`BLOCK_FRAMES`] blocks.
//!
//! For every block each source is asked for exactly one block of output.
//! Using the source's capture-time markers we know which input frame *should*
//! be playing at the block's start time. The difference between that and the
//! frame we're actually at (`e`) drives the alignment:
//!
//! * `e` large and positive (we're ahead – source started late, or was
//!   starved) → feed silence instead of input until it lines up;
//! * `e` large and negative (we're behind – late data piled up) → drop input;
//! * small `e` (clock drift) → nudge the resampler ratio (±0.5 %), never
//!   dropping samples.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

use rubato::audioadapter_buffers::direct::SequentialSliceOfVecs;
use rubato::{
    Adjustable, Async, FixedAsync, Resampler, SincInterpolationParameters, SincInterpolationType,
    WindowFunction,
};

use crate::meters::Meters;
use crate::source::{Marker, SourceFeed};
use crate::state::OutputMode;
use crate::{BLOCK_FRAMES, OUTPUT_RATE, TICKS_PER_SEC};

/// Live controls the UI can change while recording.
#[derive(Debug)]
pub struct MixControl {
    mic_gain: AtomicU32,
    sys_gain: AtomicU32,
    pub mic_muted: AtomicBool,
    pub paused: AtomicBool,
}

impl MixControl {
    pub fn new(mic_gain: f32, sys_gain: f32) -> Self {
        Self {
            mic_gain: AtomicU32::new(mic_gain.to_bits()),
            sys_gain: AtomicU32::new(sys_gain.to_bits()),
            mic_muted: AtomicBool::new(false),
            paused: AtomicBool::new(false),
        }
    }
    pub fn mic_gain(&self) -> f32 {
        f32::from_bits(self.mic_gain.load(Ordering::Relaxed))
    }
    pub fn sys_gain(&self) -> f32 {
        f32::from_bits(self.sys_gain.load(Ordering::Relaxed))
    }
    pub fn set_mic_gain(&self, g: f32) {
        self.mic_gain.store(g.clamp(0.0, 4.0).to_bits(), Ordering::Relaxed)
    }
    pub fn set_sys_gain(&self, g: f32) {
        self.sys_gain.store(g.clamp(0.0, 4.0).to_bits(), Ordering::Relaxed)
    }
}

impl Default for MixControl {
    fn default() -> Self {
        Self::new(1.0, 1.0)
    }
}

/// Per-source health counters published by the mixer.
#[derive(Debug, Default)]
pub struct TrackStats {
    /// Blocks where the ring didn't have enough input.
    pub starved_blocks: AtomicU64,
    /// Frames of silence inserted to align.
    pub inserted_frames: AtomicU64,
    /// Frames dropped to align.
    pub dropped_frames: AtomicU64,
    /// Latest alignment error in microseconds (signed, stored as i64 bits).
    pub error_us: std::sync::atomic::AtomicI64,
}

/// Errors beyond this are corrected by inserting/dropping, not resampling.
const HARD_LIMIT_SEC: f64 = 0.010;
/// Max relative resampling correction.
const MAX_NUDGE: f64 = 0.005;
/// Seconds over which a small error is corrected.
const CORRECTION_SEC: f64 = 2.0;

pub struct Track {
    feed: Option<SourceFeed>,
    resampler: Async<f32>,
    read_idx: u64,
    marker: Option<Marker>,
    /// Aligned at least once since (re)open.
    locked: bool,
    in_buf: [Vec<f32>; 2],
    out_buf: [Vec<f32>; 2],
    pub stats: Arc<TrackStats>,
}

fn make_resampler(rate: u32) -> Async<f32> {
    let params = SincInterpolationParameters {
        sinc_len: 128,
        f_cutoff: Some(0.925),
        oversampling_factor: 128,
        interpolation: SincInterpolationType::Linear,
        window: WindowFunction::BlackmanHarris2,
    };
    Async::new_sinc(OUTPUT_RATE as f64 / rate as f64, 1.1, &params, BLOCK_FRAMES, 2, FixedAsync::Output)
        .expect("valid resampler parameters")
}

impl Track {
    pub fn new(feed: Option<SourceFeed>, stats: Arc<TrackStats>) -> Self {
        let rate = feed.as_ref().map(|f| f.rate).unwrap_or(OUTPUT_RATE);
        let resampler = make_resampler(rate);
        let max_in = resampler.input_frames_max();
        Self {
            feed,
            resampler,
            read_idx: 0,
            marker: None,
            locked: false,
            in_buf: [vec![0.0; max_in], vec![0.0; max_in]],
            out_buf: [vec![0.0; BLOCK_FRAMES], vec![0.0; BLOCK_FRAMES]],
            stats,
        }
    }

    pub fn feed(&self) -> Option<&SourceFeed> {
        self.feed.as_ref()
    }

    /// Swap in a new source (e.g. re-opened device). Timeline continues.
    pub fn replace(&mut self, feed: Option<SourceFeed>) {
        let stats = self.stats.clone();
        *self = Track::new(feed, stats);
    }

    /// Render one block whose first frame is at time `tb`.
    /// Result is in `self.out_buf` (stereo, planar).
    pub fn render(&mut self, tb: i64) -> &[Vec<f32>; 2] {
        let Some(feed) = self.feed.as_mut() else {
            for ch in &mut self.out_buf {
                ch.fill(0.0);
            }
            return &self.out_buf;
        };
        while let Ok(m) = feed.markers.pop() {
            self.marker = Some(m);
        }
        let rate = feed.rate as f64;
        let hard = rate * HARD_LIMIT_SEC;

        // How many leading frames of this block's input must be silence.
        let mut leading_silence = usize::MAX; // no marker yet → all silence
        if let Some(m) = self.marker {
            let expected = m.index as f64 + (tb - m.time) as f64 * rate / TICKS_PER_SEC as f64;
            // The resampler's output lags its input by a fixed delay.
            let delay_in = self.resampler.output_delay() as f64 * rate / OUTPUT_RATE as f64;
            let mut e = self.read_idx as f64 - delay_in - expected;
            // Until first locked on, correct any error exactly rather than slewing.
            let limit = if self.locked { hard } else { 0.5 };
            if e < -limit {
                let avail = feed.samples.slots() / 2;
                let drop = ((-e).round() as usize).min(avail);
                if drop > 0 {
                    if let Ok(chunk) = feed.samples.read_chunk(drop * 2) {
                        chunk.commit_all();
                    }
                    self.read_idx += drop as u64;
                    e += drop as f64;
                    self.stats.dropped_frames.fetch_add(drop as u64, Ordering::Relaxed);
                }
            }
            self.stats.error_us.store((e / rate * 1e6) as i64, Ordering::Relaxed);
            let nudge = if e.abs() <= limit { (e / (CORRECTION_SEC * rate)).clamp(-MAX_NUDGE, MAX_NUDGE) } else { 0.0 };
            let _ = self.resampler.set_resample_ratio_relative(1.0 + nudge, true);
            leading_silence = if e > limit { e.round() as usize } else { 0 };
            if e > -limit && e < limit {
                self.locked = true;
            }
        }

        let need = self.resampler.input_frames_next();
        for ch in &mut self.in_buf {
            ch.resize(need, 0.0);
            ch.fill(0.0);
        }
        let zeros = leading_silence.min(need);
        if zeros > 0 && self.marker.is_some() {
            self.stats.inserted_frames.fetch_add(zeros as u64, Ordering::Relaxed);
        }
        let want = need - zeros;
        if want > 0 {
            let avail = feed.samples.slots() / 2;
            let n = want.min(avail);
            if n > 0 {
                if let Ok(chunk) = feed.samples.read_chunk(n * 2) {
                    let (a, b) = chunk.as_slices();
                    for (i, s) in a.iter().chain(b.iter()).enumerate() {
                        self.in_buf[i % 2][zeros + i / 2] = *s;
                    }
                    chunk.commit_all();
                }
                self.read_idx += n as u64;
            }
            if n < want && self.marker.is_some() {
                self.stats.starved_blocks.fetch_add(1, Ordering::Relaxed);
            }
        }

        let input = SequentialSliceOfVecs::new(&self.in_buf, 2, need).expect("in_buf sized above");
        let mut output = SequentialSliceOfVecs::new_mut(&mut self.out_buf, 2, BLOCK_FRAMES).expect("out_buf is one block");
        let (_, written) = self
            .resampler
            .process_into_buffer(&input, &mut output, None)
            .expect("buffers sized by input_frames_next");
        debug_assert_eq!(written, BLOCK_FRAMES);
        &self.out_buf
    }
}

pub struct MixerCore {
    pub mic: Track,
    pub sys: Track,
    pub mode: OutputMode,
    pub control: Arc<MixControl>,
    pub meters: Arc<Meters>,
    t0: i64,
    produced: u64,
    mic_mono: Vec<f32>,
    sys_meter: Vec<f32>,
}

impl MixerCore {
    pub fn new(
        mic: Option<SourceFeed>,
        sys: Option<SourceFeed>,
        mode: OutputMode,
        control: Arc<MixControl>,
        meters: Arc<Meters>,
        t0: i64,
    ) -> Self {
        Self {
            mic: Track::new(mic, Arc::default()),
            sys: Track::new(sys, Arc::default()),
            mode,
            control,
            meters,
            t0,
            produced: 0,
            mic_mono: vec![0.0; BLOCK_FRAMES],
            sys_meter: vec![0.0; BLOCK_FRAMES * 2],
        }
    }

    /// Time of the next block's first frame.
    pub fn block_time(&self) -> i64 {
        self.t0 + (self.produced as i128 * TICKS_PER_SEC as i128 / OUTPUT_RATE as i128) as i64
    }

    pub fn produced_frames(&self) -> u64 {
        self.produced
    }

    /// Skip the timeline forward (e.g. after system sleep) so the next block
    /// starts at `t`. Sources resynchronise via their markers.
    pub fn skip_to(&mut self, t: i64) {
        let bt = self.block_time();
        self.t0 += t - bt;
    }

    /// Render one block of interleaved stereo into `out` (cleared first).
    pub fn render_block(&mut self, out: &mut Vec<f32>) {
        let tb = self.block_time();
        let gm = if self.control.mic_muted.load(Ordering::Relaxed) { 0.0 } else { self.control.mic_gain() };
        let gs = self.control.sys_gain();

        let mic = self.mic.render(tb);
        for ((m, l), r) in self.mic_mono.iter_mut().zip(&mic[0]).zip(&mic[1]) {
            *m = 0.5 * (l + r) * gm;
        }
        let sys = self.sys.render(tb);
        out.clear();
        out.reserve(BLOCK_FRAMES * 2);
        for (i, ((&m, &l), &r)) in self.mic_mono.iter().zip(&sys[0]).zip(&sys[1]).enumerate() {
            let (sl, sr) = (l * gs, r * gs);
            self.sys_meter[2 * i] = sl;
            self.sys_meter[2 * i + 1] = sr;
            let (l, r) = match self.mode {
                OutputMode::Mixed => (m + sl, m + sr),
                OutputMode::Split => (m, 0.5 * (sl + sr)),
            };
            out.push(l.clamp(-1.0, 1.0));
            out.push(r.clamp(-1.0, 1.0));
        }
        self.meters.feed(&self.mic_mono, &self.sys_meter);
        self.produced += BLOCK_FRAMES as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source;

    const TICK: i64 = TICKS_PER_SEC;

    fn core(mic: Option<SourceFeed>, sys: Option<SourceFeed>) -> MixerCore {
        MixerCore::new(mic, sys, OutputMode::Split, Arc::default(), Arc::default(), 0)
    }

    /// Simulated device: delivers `packet` frames per packet at nominal `rate`,
    /// but its real clock runs at `rate * (1 + drift)`. Emits a click (1.0) at
    /// a given true time.
    struct SimDevice {
        sink: source::SourceSink,
        rate: f64,
        drift: f64,
        packet: usize,
        frames: u64,
        start: i64,
        clicks: Vec<i64>,
    }

    impl SimDevice {
        fn time_of_frame(&self, idx: u64) -> i64 {
            self.start + (idx as f64 / (self.rate * (1.0 + self.drift)) * TICK as f64) as i64
        }
        /// Deliver all packets whose capture completes before `now`.
        fn pump(&mut self, now: i64) {
            loop {
                let end = self.time_of_frame(self.frames + self.packet as u64);
                if end > now {
                    break;
                }
                let t = self.time_of_frame(self.frames);
                let first = self.frames;
                let clicks: Vec<u64> = self
                    .clicks
                    .iter()
                    .map(|c| ((c - self.start) as f64 / TICK as f64 * self.rate * (1.0 + self.drift)).round() as u64)
                    .collect();
                self.sink.write_packet(self.packet, Some(t), false, false, |i| {
                    let idx = first + i as u64;
                    if clicks.contains(&idx) {
                        (1.0, 1.0)
                    } else {
                        (0.0, 0.0)
                    }
                });
                self.frames += self.packet as u64;
            }
        }
    }

    fn find_peaks(samples: &[f32], channel: usize) -> Vec<f64> {
        let frames = samples.len() / 2;
        let mut peaks = vec![];
        let mut i = 0;
        while i < frames {
            let v = samples[i * 2 + channel].abs();
            if v > 0.3 {
                // Refine to local max within 2 ms.
                let mut best = i;
                for j in i..(i + 96).min(frames) {
                    if samples[j * 2 + channel].abs() > samples[best * 2 + channel].abs() {
                        best = j;
                    }
                }
                peaks.push(best as f64 / OUTPUT_RATE as f64);
                i = best + OUTPUT_RATE as usize / 10;
            } else {
                i += 1;
            }
        }
        peaks
    }

    /// Run two simulated devices for `secs`, returns the rendered output.
    fn simulate(
        secs: f64,
        mic: (f64, f64, i64, usize), // rate, drift, start offset, packet
        sys: (f64, f64, i64, usize),
        clicks: &[f64],
        gaps: &[(f64, f64)], // sys gaps [from, to) in seconds where no packets arrive
    ) -> Vec<f32> {
        let (ms, mf) = source::channel(mic.0 as u32, 10);
        let (ss, sf) = source::channel(sys.0 as u32, 10);
        let click_t: Vec<i64> = clicks.iter().map(|c| (c * TICK as f64) as i64).collect();
        let mut md = SimDevice { sink: ms, rate: mic.0, drift: mic.1, packet: mic.3, frames: 0, start: mic.2, clicks: click_t.clone() };
        let mut sd = SimDevice { sink: ss, rate: sys.0, drift: sys.1, packet: sys.3, frames: 0, start: sys.2, clicks: click_t };
        let mut core = core(Some(mf), Some(sf));
        let latency = TICK / 10;
        let mut out = vec![];
        let mut block = vec![];
        let step = TICK / 200; // 5 ms
        let mut now = 0i64;
        let end = (secs * TICK as f64) as i64;
        while now < end {
            now += step;
            md.pump(now);
            let in_gap = gaps.iter().any(|(a, b)| {
                let t = now as f64 / TICK as f64;
                t >= *a && t < *b
            });
            if in_gap {
                // Device produces nothing; skip its frames as if time passed.
                sd.frames = ((now - sd.start) as f64 / TICK as f64 * sd.rate * (1.0 + sd.drift)) as u64;
            } else {
                sd.pump(now);
            }
            while core.block_time() + TICK / 100 <= now - latency {
                core.render_block(&mut block);
                out.extend_from_slice(&block);
            }
        }
        out
    }

    fn assert_in_sync(out: &[f32], clicks: &[f64], tol: f64) {
        let left = find_peaks(out, 0);
        let right = find_peaks(out, 1);
        assert_eq!(left.len(), clicks.len(), "mic clicks: {left:?}");
        assert_eq!(right.len(), clicks.len(), "sys clicks: {right:?}");
        for ((l, r), c) in left.iter().zip(&right).zip(clicks) {
            assert!((l - r).abs() < tol, "click at {c}: mic {l:.4} sys {r:.4}");
            assert!((l - c).abs() < tol, "click at {c}: mic at {l:.4}");
        }
    }

    #[test]
    fn same_rate_aligned() {
        let clicks = [1.0, 2.5, 4.0];
        let out = simulate(5.0, (48_000.0, 0.0, 0, 480), (48_000.0, 0.0, 0, 480), &clicks, &[]);
        assert_in_sync(&out, &clicks, 0.002);
    }

    #[test]
    fn different_rates_and_late_start() {
        let clicks = [1.0, 3.0, 5.5];
        // Mic at 44.1 kHz starting 70 ms late with 441-frame packets.
        let out = simulate(6.0, (44_100.0, 0.0, 700_000, 441), (48_000.0, 0.0, 120_000, 480), &clicks, &[]);
        assert_in_sync(&out, &clicks, 0.002);
    }

    #[test]
    fn clock_drift_is_tracked() {
        // Mic clock 300 ppm fast, sys 200 ppm slow over 60 s → ~30 ms raw drift.
        let clicks = [5.0, 30.0, 59.0];
        let out = simulate(60.0, (44_100.0, 0.0003, 0, 441), (48_000.0, -0.0002, 0, 480), &clicks, &[]);
        assert_in_sync(&out, &clicks, 0.005);
    }

    #[test]
    fn source_gaps_keep_timeline() {
        // System stops delivering for 3 s (loopback idle without keep-alive).
        let clicks = [1.0, 6.0];
        let out = simulate(8.0, (48_000.0, 0.0, 0, 480), (48_000.0, 0.0, 0, 480), &clicks, &[(2.0, 5.0)]);
        assert_in_sync(&out, &clicks, 0.002);
        let secs = out.len() as f64 / 2.0 / OUTPUT_RATE as f64;
        assert!((secs - 7.9).abs() < 0.05, "duration {secs}");
    }

    #[test]
    fn missing_source_renders_silence() {
        let mut c = core(None, None);
        let mut b = vec![];
        c.render_block(&mut b);
        assert_eq!(b.len(), BLOCK_FRAMES * 2);
        assert!(b.iter().all(|s| *s == 0.0));
    }

    #[test]
    fn mute_and_gain() {
        let (mut ms, mf) = source::channel(48_000, 1);
        let ctl = Arc::new(MixControl::new(0.5, 1.0));
        let mut c = MixerCore::new(Some(mf), None, OutputMode::Mixed, ctl.clone(), Arc::default(), 0);
        for k in 0..10 {
            ms.write_packet(480, Some(k * 100_000), false, false, |_| (0.8, 0.8));
        }
        let mut b = vec![];
        for _ in 0..3 {
            c.render_block(&mut b);
        }
        assert!((b[BLOCK_FRAMES] - 0.4).abs() < 0.02, "{}", b[BLOCK_FRAMES]);
        ctl.mic_muted.store(true, Ordering::Relaxed);
        c.render_block(&mut b);
        assert!(b.iter().all(|s| s.abs() < 1e-6));
    }
}
