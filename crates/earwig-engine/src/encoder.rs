//! Streaming MP3 encoder (LAME, VBR ~V2) writing to a `.partial` file.
//! `finish` flushes LAME, writes the Xing/LAME tag so players see the right
//! duration, and atomically renames to the final name.

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use mp3lame_sys as lame;

pub struct Mp3Encoder {
    gfp: *mut lame::lame_global_flags,
    out: BufWriter<File>,
    buf: Vec<u8>,
    channels: usize,
    partial: PathBuf,
    target: PathBuf,
}

// The LAME handle is only ever used from one thread at a time.
unsafe impl Send for Mp3Encoder {}

/// `target.mp3` → `target.mp3.partial`
pub fn partial_path(target: &Path) -> PathBuf {
    let mut s = target.as_os_str().to_owned();
    s.push(".partial");
    PathBuf::from(s)
}

fn lame_err(what: &str, code: i32) -> io::Error {
    io::Error::other(format!("LAME {what} failed ({code})"))
}

impl Mp3Encoder {
    /// Create an encoder writing to `<target>.partial`.
    pub fn create(target: &Path, rate: u32, channels: u16, vbr_quality: f32) -> io::Result<Self> {
        Self::create_with(target, rate, rate, channels, |gfp| unsafe {
            lame::lame_set_VBR(gfp, lame::vbr_mode::vbr_mtrh);
            lame::lame_set_VBR_quality(gfp, vbr_quality);
        })
    }

    /// Like `create`, but resampling from `input_rate` to `output_rate`
    /// (which must be a rate MP3 supports).
    pub fn create_resampled(target: &Path, input_rate: u32, output_rate: u32, channels: u16, vbr_quality: f32) -> io::Result<Self> {
        Self::create_with(target, input_rate, output_rate, channels, |gfp| unsafe {
            lame::lame_set_VBR(gfp, lame::vbr_mode::vbr_mtrh);
            lame::lame_set_VBR_quality(gfp, vbr_quality);
        })
    }

    /// Encode a size-bounded mono speech copy while resampling to 24 kHz.
    pub fn create_speech_copy(target: &Path, input_rate: u32) -> io::Result<Self> {
        Self::create_with(target, input_rate, 24_000, 1, |gfp| unsafe {
            lame::lame_set_VBR(gfp, lame::vbr_mode::vbr_off);
            lame::lame_set_brate(gfp, 40);
        })
    }

    fn create_with(
        target: &Path,
        input_rate: u32,
        output_rate: u32,
        channels: u16,
        configure_rate: impl FnOnce(*mut lame::lame_global_flags),
    ) -> io::Result<Self> {
        let partial = partial_path(target);
        let file = OpenOptions::new().create(true).write(true).truncate(true).open(&partial)?;
        unsafe {
            let gfp = lame::lame_init();
            if gfp.is_null() {
                return Err(io::Error::other("lame_init failed"));
            }
            lame::lame_set_in_samplerate(gfp, input_rate as i32);
            lame::lame_set_out_samplerate(gfp, output_rate as i32);
            lame::lame_set_num_channels(gfp, channels as i32);
            lame::lame_set_mode(gfp, if channels == 1 { lame::MPEG_mode::MONO } else { lame::MPEG_mode::JOINT_STEREO });
            configure_rate(gfp);
            lame::lame_set_quality(gfp, 3);
            lame::lame_set_bWriteVbrTag(gfp, 1);
            let rc = lame::lame_init_params(gfp);
            if rc < 0 {
                lame::lame_close(gfp);
                return Err(lame_err("init_params", rc));
            }
            Ok(Self {
                gfp,
                out: BufWriter::with_capacity(64 * 1024, file),
                buf: Vec::new(),
                channels: channels as usize,
                partial,
                target: target.to_owned(),
            })
        }
    }

    pub fn partial(&self) -> &Path {
        &self.partial
    }

    pub fn encode(&mut self, interleaved: &[f32]) -> io::Result<()> {
        let frames = interleaved.len() / self.channels;
        if frames == 0 {
            return Ok(());
        }
        let cap = frames * 5 / 4 + 7200;
        self.buf.resize(cap, 0);
        let n = unsafe {
            if self.channels == 1 {
                // The interleaved API uses a two-sample stride, even for mono input.
                lame::lame_encode_buffer_ieee_float(
                    self.gfp,
                    interleaved.as_ptr(),
                    interleaved.as_ptr(),
                    frames as i32,
                    self.buf.as_mut_ptr(),
                    cap as i32,
                )
            } else {
                lame::lame_encode_buffer_interleaved_ieee_float(
                    self.gfp,
                    interleaved.as_ptr(),
                    frames as i32,
                    self.buf.as_mut_ptr(),
                    cap as i32,
                )
            }
        };
        if n < 0 {
            return Err(lame_err("encode", n));
        }
        self.out.write_all(&self.buf[..n as usize])
    }

    /// Push buffered bytes to the OS so a crash keeps them.
    pub fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }

    /// Flush, write the VBR tag, sync, and rename `.partial` → target.
    /// Returns the final path.
    pub fn finish(mut self) -> io::Result<PathBuf> {
        self.buf.resize(7200, 0);
        let n = unsafe { lame::lame_encode_flush(self.gfp, self.buf.as_mut_ptr(), 7200) };
        if n < 0 {
            return Err(lame_err("flush", n));
        }
        self.out.write_all(&self.buf[..n as usize])?;
        self.out.flush()?;

        let mut tag = vec![0u8; 2880];
        let tn = unsafe { lame::lame_get_lametag_frame(self.gfp, tag.as_mut_ptr(), tag.len()) };
        let f = self.out.get_mut();
        if tn > 0 && tn <= tag.len() {
            f.seek(SeekFrom::Start(0))?;
            f.write_all(&tag[..tn])?;
        }
        f.sync_all()?;
        let partial = self.partial.clone();
        let target = self.target.clone();
        drop(self);
        std::fs::rename(&partial, &target)?;
        Ok(target)
    }
}

impl Drop for Mp3Encoder {
    fn drop(&mut self) {
        unsafe { lame::lame_close(self.gfp) };
    }
}

/// Encode an iterator of interleaved stereo chunks to `target` in one go.
pub fn encode_all(
    target: &Path,
    rate: u32,
    channels: u16,
    mut next: impl FnMut(&mut Vec<f32>) -> io::Result<()>,
) -> io::Result<PathBuf> {
    let mut enc = Mp3Encoder::create(target, rate, channels, 2.0)?;
    let mut chunk = Vec::new();
    loop {
        next(&mut chunk)?;
        if chunk.is_empty() {
            break;
        }
        enc.encode(&chunk)?;
    }
    enc.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_and_renames() {
        let dir = std::env::temp_dir().join(format!("earwig-enc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("t.mp3");
        let mut enc = Mp3Encoder::create(&target, 48_000, 2, 2.0).unwrap();
        assert!(partial_path(&target).exists());
        let tone: Vec<f32> = (0..48_000 * 2)
            .map(|i| ((i / 2) as f32 * 440.0 * std::f32::consts::TAU / 48_000.0).sin() * 0.5)
            .collect();
        for c in tone.chunks(960) {
            enc.encode(c).unwrap();
        }
        let out = enc.finish().unwrap();
        assert_eq!(out, target);
        assert!(!partial_path(&target).exists());
        let bytes = std::fs::read(&target).unwrap();
        assert!(bytes.len() > 5_000, "{} bytes", bytes.len());
        assert_eq!(bytes[0], 0xFF); // frame sync
        let head = &bytes[..400];
        assert!(head.windows(4).any(|w| w == b"Xing" || w == b"Info"), "VBR tag present");
        std::fs::remove_dir_all(dir).ok();
    }
}
