//! Crash-safe backup: 16-bit stereo PCM WAV appended continuously, with the
//! header rewritten at every checkpoint. Recovery ignores the header's sizes
//! and trusts the file length, so even a torn write loses at most one
//! checkpoint interval.

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

const HEADER_LEN: u64 = 44;

pub struct BackupWriter {
    out: BufWriter<File>,
    rate: u32,
    channels: u16,
    data_bytes: u64,
}

fn header(rate: u32, channels: u16, data_bytes: u64) -> [u8; 44] {
    let data = data_bytes.min(u32::MAX as u64 - 36) as u32;
    let block_align = channels * 2;
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36 + data).to_le_bytes());
    h[8..12].copy_from_slice(b"WAVE");
    h[12..16].copy_from_slice(b"fmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    h[22..24].copy_from_slice(&channels.to_le_bytes());
    h[24..28].copy_from_slice(&rate.to_le_bytes());
    h[28..32].copy_from_slice(&(rate * block_align as u32).to_le_bytes());
    h[32..34].copy_from_slice(&block_align.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data.to_le_bytes());
    h
}

impl BackupWriter {
    pub fn create(path: &Path, rate: u32, channels: u16) -> io::Result<Self> {
        let mut f = OpenOptions::new().create(true).write(true).truncate(true).open(path)?;
        f.write_all(&header(rate, channels, 0))?;
        Ok(Self { out: BufWriter::with_capacity(256 * 1024, f), rate, channels, data_bytes: 0 })
    }

    pub fn write(&mut self, interleaved: &[f32]) -> io::Result<()> {
        let mut buf = [0u8; 2048];
        for chunk in interleaved.chunks(1024) {
            for (i, s) in chunk.iter().enumerate() {
                let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                buf[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
            }
            self.out.write_all(&buf[..chunk.len() * 2])?;
        }
        self.data_bytes += interleaved.len() as u64 * 2;
        Ok(())
    }

    /// Flush buffered audio and rewrite the header so the file is valid as-is.
    pub fn checkpoint(&mut self) -> io::Result<()> {
        self.out.flush()?;
        let f = self.out.get_mut();
        f.seek(SeekFrom::Start(0))?;
        f.write_all(&header(self.rate, self.channels, self.data_bytes))?;
        f.seek(SeekFrom::End(0))?;
        f.sync_data()
    }

    pub fn finish(mut self) -> io::Result<()> {
        self.checkpoint()
    }
}

/// Reads a backup written by [`BackupWriter`], trusting file length over header.
pub struct BackupReader {
    file: io::BufReader<File>,
    pub rate: u32,
    pub channels: u16,
    pub frames: u64,
}

impl BackupReader {
    pub fn open(path: &Path) -> io::Result<Self> {
        let mut f = File::open(path)?;
        let len = f.metadata()?.len();
        let mut h = [0u8; 44];
        f.read_exact(&mut h)?;
        if &h[0..4] != b"RIFF" || &h[8..12] != b"WAVE" || &h[36..40] != b"data" {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "not an Earwig backup"));
        }
        let channels = u16::from_le_bytes([h[22], h[23]]).max(1);
        let rate = u32::from_le_bytes([h[24], h[25], h[26], h[27]]);
        let frames = len.saturating_sub(HEADER_LEN) / (channels as u64 * 2);
        Ok(Self { file: io::BufReader::with_capacity(256 * 1024, f), rate, channels, frames })
    }

    /// Read up to `max_frames` frames as interleaved f32. Empty at EOF.
    pub fn read(&mut self, max_frames: usize, out: &mut Vec<f32>) -> io::Result<()> {
        out.clear();
        let want = max_frames * self.channels as usize * 2;
        let mut bytes = vec![0u8; want];
        let mut got = 0;
        while got < want {
            let n = self.file.read(&mut bytes[got..])?;
            if n == 0 {
                break;
            }
            got += n;
        }
        let whole = got - got % (self.channels as usize * 2);
        out.extend(bytes[..whole].as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b) as f32 / 32768.0));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_torn_tail() {
        let dir = std::env::temp_dir().join(format!("earwig-backup-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("b.wav");
        let mut w = BackupWriter::create(&p, 48_000, 2).unwrap();
        let data: Vec<f32> = (0..9600).map(|i| ((i % 100) as f32 / 100.0) - 0.5).collect();
        w.write(&data).unwrap();
        w.checkpoint().unwrap();
        w.write(&data).unwrap();
        // Simulate crash: flush data but never rewrite header.
        w.out.flush().unwrap();
        drop(w);
        // Plus a torn half-frame.
        OpenOptions::new().append(true).open(&p).unwrap().write_all(&[1, 2, 3]).unwrap();

        let mut r = BackupReader::open(&p).unwrap();
        assert_eq!(r.rate, 48_000);
        assert_eq!(r.frames, 9600);
        let mut out = vec![];
        let mut total = 0;
        loop {
            r.read(1000, &mut out).unwrap();
            if out.is_empty() {
                break;
            }
            total += out.len();
        }
        assert_eq!(total, 19200);
        std::fs::remove_dir_all(dir).ok();
    }
}
