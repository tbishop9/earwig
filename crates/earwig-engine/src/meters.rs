//! Level meters. The mixer accumulates; the UI timer drains.

use std::sync::Mutex;

use serde::Serialize;

#[derive(Debug, Default, Clone, Copy)]
struct Accum {
    peak: f32,
    sum_sq: f64,
    count: u64,
}

impl Accum {
    fn feed(&mut self, samples: impl Iterator<Item = f32>) {
        for s in samples {
            let a = s.abs();
            if a > self.peak {
                self.peak = a;
            }
            self.sum_sq += (s as f64) * (s as f64);
            self.count += 1;
        }
    }

    fn take(&mut self) -> (f32, f32) {
        let rms = if self.count > 0 { (self.sum_sq / self.count as f64).sqrt() as f32 } else { 0.0 };
        let peak = self.peak;
        *self = Accum::default();
        (peak, rms)
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MeterReading {
    pub mic_peak: f32,
    pub mic_rms: f32,
    pub sys_peak: f32,
    pub sys_rms: f32,
}

#[derive(Debug, Default)]
pub struct Meters {
    inner: Mutex<(Accum, Accum)>,
}

impl Meters {
    /// Feed one block of post-gain mic (mono) and system (stereo interleaved) samples.
    pub fn feed(&self, mic: &[f32], sys: &[f32]) {
        if let Ok(mut g) = self.inner.lock() {
            g.0.feed(mic.iter().copied());
            g.1.feed(sys.iter().copied());
        }
    }

    /// Read and reset levels accumulated since the previous call.
    pub fn take(&self) -> MeterReading {
        let Ok(mut g) = self.inner.lock() else { return MeterReading::default() };
        let (mic_peak, mic_rms) = g.0.take();
        let (sys_peak, sys_rms) = g.1.take();
        MeterReading { mic_peak, mic_rms, sys_peak, sys_rms }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peak_and_rms() {
        let m = Meters::default();
        m.feed(&[0.5, -0.5, 0.5, -0.5], &[1.0, 0.0]);
        let r = m.take();
        assert_eq!(r.mic_peak, 0.5);
        assert!((r.mic_rms - 0.5).abs() < 1e-6);
        assert_eq!(r.sys_peak, 1.0);
        assert_eq!(m.take(), MeterReading::default());
    }
}
